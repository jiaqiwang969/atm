import { spawn, spawnSync } from 'node:child_process'
import path from 'node:path'
import process from 'node:process'
import { fileURLToPath } from 'node:url'

const __filename = fileURLToPath(import.meta.url)
const __dirname = path.dirname(__filename)
const repoRoot = path.resolve(__dirname, '..')

function run(command, args) {
  return spawnSync(command, args, {
    cwd: repoRoot,
    encoding: 'utf8'
  })
}

function loadProcessTable() {
  const result = run('ps', ['-axo', 'pid=,ppid=,command='])
  if (result.status !== 0) {
    throw new Error(result.stderr || 'failed to read process table')
  }

  return result.stdout
    .split('\n')
    .map(line => line.trim())
    .filter(Boolean)
    .map(line => {
      const match = line.match(/^(\d+)\s+(\d+)\s+(.*)$/)
      if (!match) return null
      return {
        pid: Number(match[1]),
        ppid: Number(match[2]),
        command: match[3]
      }
    })
    .filter(Boolean)
}

function matchesRepoDevRoot(command) {
  return (
    command.includes(`${repoRoot}/node_modules/.bin/tauri dev`) ||
    command.includes(`${repoRoot}/node_modules/.bin/vite`)
  )
}

function collectDescendants(rootPids, processTable) {
  const byParent = new Map()
  for (const proc of processTable) {
    const children = byParent.get(proc.ppid) || []
    children.push(proc.pid)
    byParent.set(proc.ppid, children)
  }

  const result = new Set()
  const queue = [...rootPids]
  while (queue.length > 0) {
    const pid = queue.shift()
    if (result.has(pid)) continue
    result.add(pid)
    const children = byParent.get(pid) || []
    queue.push(...children)
  }
  return result
}

function findPortListenerPids() {
  const result = run('lsof', ['-ti', 'tcp:1420', '-sTCP:LISTEN'])
  if (result.status !== 0 && result.status !== 1) {
    throw new Error(result.stderr || 'failed to inspect port 1420')
  }

  return new Set(
    result.stdout
      .split('\n')
      .map(line => line.trim())
      .filter(Boolean)
      .map(Number)
      .filter(Number.isFinite)
  )
}

function waitForExit(pid, timeoutMs) {
  const start = Date.now()
  while (Date.now() - start < timeoutMs) {
    const probe = spawnSync('kill', ['-0', String(pid)], { encoding: 'utf8' })
    if (probe.status !== 0) {
      return true
    }
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 100)
  }
  return false
}

function stopStaleDevProcesses() {
  const processTable = loadProcessTable()
  const repoDevRoots = processTable
    .filter(proc => matchesRepoDevRoot(proc.command))
    .map(proc => proc.pid)

  const candidatePids = collectDescendants(repoDevRoots, processTable)
  const portListenerPids = findPortListenerPids()

  for (const pid of portListenerPids) {
    const proc = processTable.find(item => item.pid === pid)
    if (proc && proc.command.includes(repoRoot)) {
      candidatePids.add(pid)
    }
  }

  candidatePids.delete(process.pid)

  if (candidatePids.size === 0) {
    return []
  }

  const orderedPids = [...candidatePids].sort((a, b) => b - a)
  for (const pid of orderedPids) {
    spawnSync('kill', ['-TERM', String(pid)], { encoding: 'utf8' })
  }

  for (const pid of orderedPids) {
    if (!waitForExit(pid, 1500)) {
      spawnSync('kill', ['-KILL', String(pid)], { encoding: 'utf8' })
    }
  }

  return orderedPids
}

const stoppedPids = stopStaleDevProcesses()
if (stoppedPids.length > 0) {
  console.log(`[tauri:dev:restart] Stopped stale dev processes: ${stoppedPids.join(', ')}`)
} else {
  console.log('[tauri:dev:restart] No stale dev processes found')
}

const tauriBin = path.join(repoRoot, 'node_modules', '.bin', 'tauri')
const child = spawn(tauriBin, ['dev'], {
  cwd: repoRoot,
  stdio: 'inherit',
  env: process.env
})

child.on('exit', code => {
  process.exit(code ?? 0)
})

child.on('error', error => {
  console.error('[tauri:dev:restart] Failed to start tauri dev:', error)
  process.exit(1)
})
