import loading from '../assets/brand/loading.svg?raw'
import logo from '../assets/brand/logo.svg?raw'
import wordmark from '../assets/brand/wordmark.svg?raw'

/** The brand files are trusted and ship with the app. They are placed inline so they follow the light and dark colours. */
const Brand = ({ svg, width }: { svg: string; width: number }) => (
  <span className="brand block shrink-0" style={{ width }} dangerouslySetInnerHTML={{ __html: svg }} />
)

export const Logo = ({ size = 26 }: { size?: number }) => <Brand svg={logo} width={size} />
export const LoadingLogo = () => <Brand svg={loading} width={72} />
export const Wordmark = ({ width = 112 }: { width?: number }) => <Brand svg={wordmark} width={width} />
