use super::traits::{AccountStorage, StorageError, SyncableAccount};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::Manager;

const SCHEMA_VERSION: i32 = 2;

fn default_schema_version() -> i32 {
    SCHEMA_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DeletedRecord {
    id: String,
    version: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AccountStore<T> {
    #[serde(default = "default_schema_version")]
    schema_version: i32,
    version: i64,
    current_account_id: Option<String>,
    accounts: Vec<T>,
    deletions: Vec<DeletedRecord>,
}

impl<T> Default for AccountStore<T> {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            version: 0,
            current_account_id: None,
            accounts: Vec::new(),
            deletions: Vec::new(),
        }
    }
}

impl<T> AccountStore<T> {
    fn next_version(&mut self) -> i64 {
        self.version += 1;
        self.version
    }
}

/// 通用本地文件存储
pub struct GenericLocalStorage<T: SyncableAccount> {
    storage_path: PathBuf,
    lock: Mutex<()>,
    _phantom: PhantomData<T>,
}

impl<T: SyncableAccount> GenericLocalStorage<T> {
    pub fn new(app_handle: &tauri::AppHandle) -> Result<Self, StorageError> {
        let app_data_dir = app_handle.path().app_data_dir()?;
        fs::create_dir_all(&app_data_dir)?;

        Ok(Self {
            storage_path: app_data_dir.join(T::storage_file_name()),
            lock: Mutex::new(()),
            _phantom: PhantomData,
        })
    }

    pub fn new_with_path(storage_path: PathBuf) -> Self {
        Self {
            storage_path,
            lock: Mutex::new(()),
            _phantom: PhantomData,
        }
    }

    fn read_store_locked(&self) -> Result<AccountStore<T>, StorageError> {
        if !self.storage_path.exists() {
            return Ok(AccountStore::default());
        }

        let content = fs::read_to_string(&self.storage_path)?;
        if content.trim().is_empty() {
            return Ok(AccountStore::default());
        }

        let store: AccountStore<T> = serde_json::from_str(&content)?;
        if store.schema_version != SCHEMA_VERSION {
            return Err(format!(
                "Unsupported {} account schema version: {}",
                T::platform_name(),
                store.schema_version
            )
            .into());
        }

        Ok(store)
    }

    fn write_store_locked(&self, store: &AccountStore<T>) -> Result<(), StorageError> {
        if let Some(parent) = self.storage_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let temp_path = self.storage_path.with_extension("tmp");
        let content = serde_json::to_string_pretty(store)?;

        fs::write(&temp_path, content)?;

        match fs::rename(&temp_path, &self.storage_path) {
            Ok(_) => Ok(()),
            Err(e) => {
                let _ = fs::remove_file(&temp_path);
                Err(format!("Failed to rename temp file: {}", e).into())
            }
        }
    }

    fn read_store(&self) -> Result<AccountStore<T>, StorageError> {
        let _guard = self.lock.lock().unwrap();
        self.read_store_locked()
    }

    fn write_store(&self, store: &AccountStore<T>) -> Result<(), StorageError> {
        let _guard = self.lock.lock().unwrap();
        self.write_store_locked(store)
    }

    fn update_store<R>(
        &self,
        op: impl FnOnce(&mut AccountStore<T>) -> Result<R, StorageError>,
    ) -> Result<R, StorageError> {
        let _guard = self.lock.lock().unwrap();
        let mut store = self.read_store_locked()?;
        let result = op(&mut store)?;
        self.write_store_locked(&store)?;
        Ok(result)
    }

    pub async fn get_current_account_id(&self) -> Result<Option<String>, StorageError> {
        let store = self.read_store()?;
        Ok(store.current_account_id)
    }

    pub async fn set_current_account_id(&self, id: Option<String>) -> Result<(), StorageError> {
        self.update_store(|store| {
            store.current_account_id = id;
            Ok(())
        })
    }

    pub async fn replace_all(
        &self,
        mut accounts: Vec<T>,
        deletions: Vec<String>,
        version: i64,
        current_account_id: Option<String>,
    ) -> Result<(), StorageError> {
        for account in &mut accounts {
            account.set_deleted(false);
        }

        let store = AccountStore {
            schema_version: SCHEMA_VERSION,
            version,
            current_account_id,
            accounts,
            deletions: deletions
                .into_iter()
                .map(|id| DeletedRecord { id, version: 0 })
                .collect(),
        };

        self.write_store(&store)
    }

    pub fn get_local_version(&self) -> Result<i64, StorageError> {
        let store = self.read_store()?;
        Ok(store.version)
    }

    pub fn get_deletions(&self) -> Result<Vec<String>, StorageError> {
        let store = self.read_store()?;
        Ok(store.deletions.iter().map(|d| d.id.clone()).collect())
    }

    pub async fn save_accounts_batch(&self, accounts: &[T]) -> Result<(), StorageError> {
        if accounts.is_empty() {
            return Ok(());
        }

        self.update_store(|store| {
            let mut account_index = HashMap::with_capacity(store.accounts.len() + accounts.len());

            for (index, account) in store.accounts.iter().enumerate() {
                account_index.insert(account.id().to_string(), index);
            }

            for account in accounts {
                let mut account = account.clone();
                account.set_deleted(false);

                if account.version() <= 0 {
                    account.set_version(store.next_version());
                } else if account.version() > store.version {
                    store.version = account.version();
                }

                let account_id = account.id().to_string();

                if let Some(existing_index) = account_index.get(&account_id).copied() {
                    store.accounts[existing_index] = account;
                } else {
                    let insert_index = store.accounts.len();
                    store.accounts.push(account);
                    account_index.insert(account_id.clone(), insert_index);
                }

                store.deletions.retain(|deleted| deleted.id != account_id);
            }

            Ok(())
        })
    }
}

#[async_trait::async_trait]
impl<T: SyncableAccount> AccountStorage<T> for GenericLocalStorage<T> {
    async fn save_account(&self, account: &T) -> Result<(), StorageError> {
        self.update_store(|store| {
            let mut account = account.clone();
            account.set_deleted(false);

            if account.version() <= 0 {
                account.set_version(store.next_version());
            } else if account.version() > store.version {
                store.version = account.version();
            }

            let account_id = account.id().to_string();
            store.accounts.retain(|a| a.id() != account_id);
            store.accounts.push(account);
            store.deletions.retain(|d| d.id != account_id);

            Ok(())
        })
    }

    async fn load_accounts(&self) -> Result<Vec<T>, StorageError> {
        let store = self.read_store()?;
        Ok(store
            .accounts
            .into_iter()
            .filter(|a| !a.is_deleted())
            .collect())
    }

    async fn get_account(&self, id: &str) -> Result<Option<T>, StorageError> {
        let store = self.read_store()?;
        Ok(store
            .accounts
            .into_iter()
            .find(|a| a.id() == id && !a.is_deleted()))
    }

    async fn update_account(&self, account: &T) -> Result<(), StorageError> {
        self.save_account(account).await
    }

    async fn delete_account(&self, id: &str) -> Result<bool, StorageError> {
        self.update_store(|store| {
            let initial_len = store.accounts.len();

            store.accounts.retain(|a| a.id() != id);
            store.deletions.retain(|d| d.id != id);

            let version = store.next_version();
            store.deletions.push(DeletedRecord {
                id: id.to_string(),
                version,
            });

            if store.current_account_id.as_deref() == Some(id) {
                store.current_account_id = store.accounts.first().map(|a| a.id().to_string());
            }

            Ok(store.accounts.len() < initial_len)
        })
    }

    async fn clear_all_accounts(&self) -> Result<(), StorageError> {
        self.write_store(&AccountStore::default())
    }

    fn storage_type(&self) -> &'static str {
        match T::platform_name() {
            "antigravity" => "antigravity_local_file",
            "windsurf" => "windsurf_local_file",
            _ => "generic_local_file",
        }
    }

    async fn is_available(&self) -> bool {
        self.storage_path
            .parent()
            .map(|p| p.exists() || fs::create_dir_all(p).is_ok())
            .unwrap_or(false)
    }
}
