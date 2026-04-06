<template>
  <div class="rounded-lg border border-border bg-muted/10 p-3 h-[280px] flex flex-col">
    <div class="mb-2 flex shrink-0 items-center justify-between gap-2">
      <div class="flex min-w-0 items-center gap-2">
        <h4 class="m-0 text-[13px] font-semibold text-text-secondary">{{ $t('platform.openai.codexDialog.monthlyTrend') }}</h4>
        <span v-if="scopeLabel" class="badge badge--sm truncate max-w-[180px]">{{ scopeLabel }}</span>
      </div>
      <div class="flex flex-wrap items-center justify-end gap-3 text-[11px]">
        <button
          v-if="!isMultiSeries"
          class="flex items-center gap-1 transition-opacity hover:opacity-70"
          :class="activeMetric === 'both' ? 'opacity-100' : 'opacity-40'"
          @click="activeMetric = 'both'"
        >
          <span class="flex items-center gap-1">
            <span class="h-2 w-2 rounded-full bg-[#4c6ef5]"></span>
            <span class="h-2 w-2 rounded-full bg-[#f783ac]"></span>
          </span>
          {{ $t('platform.openai.codexDialog.requests') }}/{{ $t('platform.openai.codexDialog.tokens') }}
        </button>
        <button
          class="flex items-center gap-1 transition-opacity hover:opacity-70"
          :class="activeMetric === 'requests' ? 'opacity-100' : 'opacity-40'"
          @click="activeMetric = 'requests'"
        >
          <span class="h-2.5 w-2.5 rounded-full bg-[#4c6ef5]"></span>
          {{ $t('platform.openai.codexDialog.requests') }}
        </button>
        <button
          class="flex items-center gap-1 transition-opacity hover:opacity-70"
          :class="activeMetric === 'tokens' ? 'opacity-100' : 'opacity-40'"
          @click="activeMetric = 'tokens'"
        >
          <span class="h-2.5 w-2.5 rounded-full bg-[#f783ac]"></span>
          {{ $t('platform.openai.codexDialog.tokens') }}
        </button>
      </div>
    </div>

    <div
      v-if="isMultiSeries && chartLegendItems.length > 0"
      class="mb-2 flex max-h-[48px] shrink-0 flex-wrap gap-2 overflow-y-auto pr-1"
    >
      <span
        v-for="item in chartLegendItems"
        :key="item.key"
        class="inline-flex items-center gap-1.5 rounded-full border border-border/70 bg-background/70 px-2 py-1 text-[11px] text-text-secondary"
      >
        <span class="h-2 w-2 rounded-full" :style="{ backgroundColor: item.color }"></span>
        <span class="truncate max-w-[120px]">{{ item.label }}</span>
      </span>
    </div>

    <div v-if="loading && !hasRenderableData" class="flex flex-1 flex-col items-center justify-center gap-2 text-text-muted">
      <span class="spinner spinner--sm"></span>
    </div>

    <div v-else-if="!hasRenderableData" class="flex flex-1 flex-col items-center justify-center gap-2 text-text-muted">
      <svg width="32" height="32" viewBox="0 0 24 24" fill="currentColor" class="opacity-50">
        <path d="M19 3H5c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V5c0-1.1-.9-2-2-2zM9 17H7v-7h2v7zm4 0h-2V7h2v10zm4 0h-2v-4h2v4z"/>
      </svg>
      <p class="m-0 text-[12px]">{{ $t('platform.openai.codexDialog.noData') }}</p>
    </div>

    <div v-else class="relative min-h-0 flex-1">
      <Line :key="chartKey" :data="lineChartData" :options="chartOptions" />
    </div>
  </div>
</template>

<script setup>
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Line } from 'vue-chartjs'
import { Chart as ChartJS, CategoryScale, LinearScale, PointElement, LineElement, Tooltip, Legend } from 'chart.js'

ChartJS.register(CategoryScale, LinearScale, PointElement, LineElement, Tooltip, Legend)

const { t: $t } = useI18n()

const DEFAULT_SERIES_COLORS = [
  '#4c6ef5',
  '#12b886',
  '#f783ac',
  '#f59f00',
  '#228be6',
  '#e8590c',
  '#2f9e44',
  '#ae3ec9',
  '#0ca678',
  '#c2255c'
]

const props = defineProps({
  loading: {
    type: Boolean,
    default: false
  },
  chartData: {
    type: Array,
    default: () => []
  },
  memberSeries: {
    type: Array,
    default: () => []
  },
  scopeLabel: {
    type: String,
    default: ''
  }
})

const activeMetric = ref('both')
const chartKey = ref(0)
const currentTheme = ref('light')

const isMultiSeries = computed(() => Array.isArray(props.memberSeries) && props.memberSeries.length > 0)

const requestsLabel = computed(() => $t('platform.openai.codexDialog.requests'))
const tokensLabel = computed(() => $t('platform.openai.codexDialog.tokens'))

const readTheme = () => {
  if (typeof document === 'undefined') {
    return 'light'
  }
  return document.documentElement.dataset.theme || document.documentElement.getAttribute('data-theme') || 'light'
}

const resolveCssVar = (name, fallback) => {
  if (typeof document === 'undefined') {
    return fallback
  }
  const value = getComputedStyle(document.documentElement).getPropertyValue(name)?.trim()
  return value || fallback
}

const themePalette = computed(() => {
  const theme = currentTheme.value
  const isDark = theme === 'dark'

  return {
    isDark,
    gridColor: resolveCssVar('--border', isDark ? '#404040' : '#e5e5e5'),
    legendColor: resolveCssVar('--text-secondary', isDark ? '#a3a3a3' : '#525252'),
    tooltipBg: resolveCssVar('--surface-elevated', isDark ? '#1f1f1f' : '#ffffff'),
    tooltipTitle: resolveCssVar('--text', isDark ? '#fafafa' : '#171717'),
    tooltipBody: resolveCssVar('--text-secondary', isDark ? '#a3a3a3' : '#525252'),
    tooltipBorder: resolveCssVar('--border-strong', isDark ? '#404040' : '#d4d4d4')
  }
})

const formatNumber = (v) => {
  const n = Number(v || 0)
  if (n < 1000) return n.toLocaleString()
  if (n < 1000000) return (n / 1000).toFixed(1).replace(/\.0$/, '') + 'K'
  if (n < 1000000000) return (n / 1000000).toFixed(2).replace(/\.00$/, '') + 'M'
  if (n < 1000000000000) return (n / 1000000000).toFixed(2).replace(/\.00$/, '') + 'B'
  return (n / 1000000000000).toFixed(2).replace(/\.00$/, '') + 'T'
}

const formatLabel = (dateStr) => {
  const date = new Date(dateStr)
  if (Number.isNaN(date.getTime())) return dateStr
  return `${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`
}

const hashString = (value) => {
  const source = String(value || '')
  let hash = 0
  for (let i = 0; i < source.length; i += 1) {
    hash = (hash << 5) - hash + source.charCodeAt(i)
    hash |= 0
  }
  return Math.abs(hash)
}

const resolveSeriesColor = (color, index, seed = '') => {
  const value = String(color || '').trim()
  if (value) return value
  return DEFAULT_SERIES_COLORS[(hashString(seed || index) + index) % DEFAULT_SERIES_COLORS.length]
}

const chartDateSource = computed(() => {
  if (isMultiSeries.value) {
    const source = props.memberSeries.find(series => Array.isArray(series?.stats) && series.stats.length > 0)
    return source?.stats || []
  }
  return Array.isArray(props.chartData) ? props.chartData : []
})

const hasRenderableData = computed(() => {
  if (isMultiSeries.value) {
    return props.memberSeries.some(series =>
      Array.isArray(series?.stats) && series.stats.some(item => Number(item?.requests || 0) > 0 || Number(item?.tokens || 0) > 0)
    )
  }
  return Array.isArray(props.chartData) && props.chartData.some(item => Number(item?.requests || 0) > 0 || Number(item?.tokens || 0) > 0)
})

const chartLegendItems = computed(() => {
  if (!isMultiSeries.value) {
    return []
  }
  return props.memberSeries.map((series, index) => ({
    key: series.memberCode || `member-${index}`,
    label: series.displayLabel || series.memberCode || `Member ${index + 1}`,
    color: resolveSeriesColor(series.color, index, series.memberCode)
  }))
})

const buildSingleDataset = ({ label, data, axisId, color, metricKey }) => ({
  label,
  data,
  yAxisID: axisId,
  borderColor: color,
  backgroundColor: color,
  borderWidth: 2,
  tension: 0.3,
  pointRadius: 2,
  pointHoverRadius: 5,
  fill: false,
  metricKey
})

const lineChartData = computed(() => {
  if (!hasRenderableData.value) {
    return { labels: [], datasets: [] }
  }

  const labels = chartDateSource.value.map(item => formatLabel(item.date))

  if (isMultiSeries.value) {
    const metricKey = activeMetric.value === 'tokens' ? 'tokens' : 'requests'
    const axisId = metricKey === 'tokens' ? 'yTokens' : 'yRequests'
    const datasets = props.memberSeries.map((series, index) => {
      const color = resolveSeriesColor(series.color, index, series.memberCode)
      return {
        label: series.displayLabel || series.memberCode || `Member ${index + 1}`,
        data: (Array.isArray(series.stats) ? series.stats : []).map(item => Number(item?.[metricKey] || 0)),
        yAxisID: axisId,
        borderColor: color,
        backgroundColor: color,
        borderWidth: 2,
        tension: 0.28,
        pointRadius: 1.5,
        pointHoverRadius: 4,
        fill: false,
        metricKey,
        memberCode: series.memberCode || ''
      }
    })

    return { labels, datasets }
  }

  const requests = props.chartData.map(item => item.requests || 0)
  const tokens = props.chartData.map(item => item.tokens || 0)

  if (activeMetric.value === 'requests') {
    return {
      labels,
      datasets: [
        buildSingleDataset({
          label: requestsLabel.value,
          data: requests,
          axisId: 'yRequests',
          color: '#4c6ef5',
          metricKey: 'requests'
        })
      ]
    }
  }

  if (activeMetric.value === 'tokens') {
    return {
      labels,
      datasets: [
        buildSingleDataset({
          label: tokensLabel.value,
          data: tokens,
          axisId: 'yTokens',
          color: '#f783ac',
          metricKey: 'tokens'
        })
      ]
    }
  }

  return {
    labels,
    datasets: [
      buildSingleDataset({
        label: requestsLabel.value,
        data: requests,
        axisId: 'yRequests',
        color: '#4c6ef5',
        metricKey: 'requests'
      }),
      buildSingleDataset({
        label: tokensLabel.value,
        data: tokens,
        axisId: 'yTokens',
        color: '#f783ac',
        metricKey: 'tokens'
      })
    ]
  }
})

const chartOptions = computed(() => {
  const palette = themePalette.value
  const isRequests = activeMetric.value === 'requests'
  const isTokens = activeMetric.value === 'tokens'
  const isBoth = !isMultiSeries.value && activeMetric.value === 'both'

  const createAxis = ({ position = 'left', display = true, drawOnChartArea = true }) => ({
    display,
    position,
    grid: {
      color: palette.gridColor,
      drawBorder: false,
      drawOnChartArea
    },
    ticks: {
      color: palette.legendColor,
      font: {
        size: 10
      },
      precision: 0,
      callback: (value) => {
        if (value < 1) return ''
        return formatNumber(value)
      }
    },
    min: 0,
    beginAtZero: true
  })

  return {
    responsive: true,
    maintainAspectRatio: false,
    interaction: {
      mode: 'index',
      intersect: false
    },
    plugins: {
      legend: {
        display: false
      },
      tooltip: {
        backgroundColor: palette.tooltipBg,
        titleColor: palette.tooltipTitle,
        bodyColor: palette.tooltipBody,
        borderColor: palette.tooltipBorder,
        borderWidth: 1,
        padding: 10,
        displayColors: true,
        callbacks: {
          title: (items) => {
            if (items.length > 0) {
              const index = items[0].dataIndex
              const data = chartDateSource.value[index]
              if (data) {
                return data.date
              }
            }
            return ''
          },
          label: (context) => {
            const metricKey = context.dataset?.metricKey || 'requests'
            const metricLabel = metricKey === 'tokens' ? tokensLabel.value : requestsLabel.value
            const value = Number(context.raw || 0)

            if (isMultiSeries.value) {
              return `${context.dataset?.label || metricLabel} · ${metricLabel}: ${formatNumber(value)}`
            }

            return `${metricLabel}: ${formatNumber(value)}`
          }
        }
      }
    },
    scales: {
      x: {
        grid: {
          display: false
        },
        ticks: {
          color: palette.legendColor,
          font: {
            size: 10
          },
          maxRotation: 0,
          autoSkip: true,
          maxTicksLimit: 7
        }
      },
      yRequests: createAxis({
        position: 'left',
        display: isRequests || isBoth,
        drawOnChartArea: true
      }),
      yTokens: createAxis({
        position: 'right',
        display: isTokens,
        drawOnChartArea: isBoth
      })
    }
  }
})

const updateTheme = () => {
  currentTheme.value = readTheme()
}

let observer

onMounted(() => {
  updateTheme()
  if (typeof document === 'undefined') {
    return
  }
  observer = new MutationObserver(updateTheme)
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['data-theme']
  })
})

onUnmounted(() => {
  observer?.disconnect()
})

watch(currentTheme, () => {
  chartKey.value += 1
})

watch(activeMetric, () => {
  chartKey.value += 1
})

watch(isMultiSeries, (enabled) => {
  if (enabled && activeMetric.value === 'both') {
    activeMetric.value = 'requests'
  }
})
</script>
