import { i18n } from '@/shared/i18n'

const UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']

// Making a formatter costs far more than using one, and lists use thousands:
// one of each kind and language is kept.
const numbers = new Map<string, Intl.NumberFormat>()
const moments = new Map<string, Intl.DateTimeFormat>()

/**
 * A number in the interface language, with at most `fractionDigits` decimals,
 * or exactly as many if `fixed`. What rounds to nothing is `0`, never `-0`.
 */
export function formatNumber(value: number, fractionDigits = 0, fixed = false): string {
  const locale = i18n.global.locale.value
  const key = `${locale} ${fractionDigits} ${fixed}`
  let formatter = numbers.get(key)
  if (!formatter) {
    formatter = new Intl.NumberFormat(locale, {
      maximumFractionDigits: fractionDigits,
      minimumFractionDigits: fixed ? fractionDigits : 0,
    })
    numbers.set(key, formatter)
  }
  return formatter.format(Number(value.toFixed(fractionDigits)) === 0 ? 0 : value)
}

/** A moment in the interface language. */
export function formatMoment(
  milliseconds: number,
  dateStyle: 'short' | 'medium' | undefined,
  timeStyle: 'short' | 'medium' | undefined,
): string {
  const locale = i18n.global.locale.value
  const key = `${locale} ${dateStyle} ${timeStyle}`
  let formatter = moments.get(key)
  if (!formatter) {
    formatter = new Intl.DateTimeFormat(locale, { dateStyle, timeStyle })
    moments.set(key, formatter)
  }
  return formatter.format(milliseconds)
}

/** Binary units, as disks and memory are measured: 1 KiB = 1024 B. */
export function formatBytes(bytes: number): string {
  let value = bytes
  let unit = 0
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024
    unit += 1
  }
  return `${formatNumber(value, value < 10 && unit > 0 ? 1 : 0)} ${UNITS[unit]}`
}

export function formatRate(bytesPerSecond: number): string {
  return `${formatBytes(bytesPerSecond)}/s`
}

/** `4.3 %`, `37 %`; `decimals` fixes how many, so that a changing number keeps its width. */
export function formatPercent(percent: number, decimals?: number): string {
  if (decimals !== undefined) return `${formatNumber(percent, decimals, true)} %`
  return `${formatNumber(percent, percent < 10 ? 1 : 0)} %`
}

/** The two largest units, e.g. `3 d 4 h` or `12 min`. */
export function formatDuration(totalSeconds: number): string {
  const { t } = i18n.global
  const days = Math.floor(totalSeconds / 86_400)
  const hours = Math.floor((totalSeconds % 86_400) / 3600)
  const minutes = Math.floor((totalSeconds % 3600) / 60)
  if (days > 0) return `${t('duration.days', { n: days })} ${t('duration.hours', { n: hours })}`
  if (hours > 0)
    return `${t('duration.hours', { n: hours })} ${t('duration.minutes', { n: minutes })}`
  return t('duration.minutes', { n: minutes })
}

/** Date and time to the second, in the interface language. */
export function formatDateTime(milliseconds: number): string {
  return formatMoment(milliseconds, 'short', 'medium')
}
