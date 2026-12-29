import loading from '../assets/brand/loading.svg?raw'
import logo from '../assets/brand/logo.svg?raw'
import wordmarkZh from '../assets/brand/wordmark-zh.svg?raw'
import wordmark from '../assets/brand/wordmark.svg?raw'
import type { Language } from '../i18n/languages'
import { useI18n } from '../i18n/useI18n'

/** The brand files are trusted and ship with the app. They are placed inline so they follow the light and dark colours. */
const Brand = ({ svg, width }: { svg: string; width: number }) => (
  <span className="brand block shrink-0" style={{ width }} dangerouslySetInnerHTML={{ __html: svg }} />
)

export const Logo = ({ size = 26 }: { size?: number }) => <Brand svg={logo} width={size} />
export const LoadingLogo = () => <Brand svg={loading} width={72} />

/** The name in each language. `scale` makes the names look equally strong, as their shapes differ. */
const WORDMARKS: Record<Language, { svg: string; scale: number }> = {
  en: { svg: wordmark, scale: 1 },
  'zh-CN': { svg: wordmarkZh, scale: 0.9 },
  ja: { svg: wordmark, scale: 1 },
  ko: { svg: wordmark, scale: 1 },
  ru: { svg: wordmark, scale: 1 },
  fr: { svg: wordmark, scale: 1 },
}

/** `width` is the width of the English name. */
export function Wordmark({ width = 112 }: { width?: number }) {
  const { svg, scale } = WORDMARKS[useI18n().language]
  return <Brand svg={svg} width={width * scale} />
}
