import { useState, type ReactNode } from 'react'
import { CheckIcon, CopyIcon, LoaderCircleIcon } from 'lucide-react'
import { SIGN_INS, type AiStatus, type SignIn } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'
import { errorText } from '../../lib/api'
import { IconButton } from '../../ui/Buttons'
import { takeLostKeyboard } from './keyboard'
import type { SigningIn } from './useSignIn'

const GUIDE = 'https://code.claude.com/docs/en/setup'
const COMMANDS: Record<SignIn, string> = { plan: 'claude auth login', console: 'claude auth login --console' }

const Heading = ({ children }: { children: ReactNode }) => <h2 className="font-semibold text-ink">{children}</h2>

type Props = { state: Exclude<AiStatus['state'], 'ready'>; signIn: SigningIn; checking: boolean; onCheck: () => void }

/** There is no AI that can answer yet. */
export function SetUp({ state, signIn, checking, onCheck }: Props) {
  const { t } = useI18n()
  const { ai } = t.ask
  if (state === 'signed-out') return <SignInChoice title={ai.signedOut} signIn={signIn} />
  return (
    <>
      <Heading>{ai.missing}</Heading>
      <p>{ai.howToInstall}</p>
      <div className="flex gap-2">
        <a className="primary" href={GUIDE} target="_blank" rel="noreferrer">{ai.install}</a>
        <button type="button" className="control outlined px-2.5" onClick={() => !checking && onCheck()}>{checking ? ai.checking : ai.checkAgain}</button>
      </div>
    </>
  )
}

/** Both ways open the page of Anthropic. The AI program does it all by itself. */
export function SignInChoice({ title, signIn: { way, problem, start, cancel }, children }: { title: string; signIn: SigningIn; children?: ReactNode }) {
  const { t } = useI18n()
  const { ai } = t.ask
  if (way) {
    return (
      <>
        <p role="status" className="flex items-center gap-2 font-semibold text-ink">
          <LoaderCircleIcon className="size-3.5 shrink-0 animate-spin text-accent-ink motion-reduce:animate-none" aria-hidden="true" />
          {ai.inBrowser}
        </p>
        <p className="text-xs text-muted">{ai.noPage}</p>
        <Command text={COMMANDS[way]} />
        <button ref={takeLostKeyboard} type="button" className="control outlined px-2.5" onClick={cancel}>{t.common.cancel}</button>
      </>
    )
  }
  return (
    <>
      <Heading>{title}</Heading>
      {children}
      {problem !== undefined && <p role="alert" className="text-xs text-bad">{errorText(problem, t)}</p>}
      <div className="flex w-full flex-col gap-1.5">
        {SIGN_INS.map((one) => (
          <button key={one} type="button" className="card flex flex-col rounded-md px-2.5 py-1.5 text-left" onClick={() => start(one)}>
            <span className="font-medium text-ink">{ai.ways[one].name}</span>
            <span className="text-xs text-muted">{ai.ways[one].detail}</span>
          </button>
        ))}
      </div>
    </>
  )
}

function Command({ text }: { text: string }) {
  const { t } = useI18n()
  const [isCopied, setIsCopied] = useState(false)
  const Icon = isCopied ? CheckIcon : CopyIcon
  return (
    <div className="flex w-full items-center gap-1 rounded-md bg-track pl-2">
      <code tabIndex={0} className="min-w-0 flex-1 overflow-x-auto font-mono text-xs whitespace-nowrap text-ink select-all">{text}</code>
      <IconButton label={isCopied ? t.ask.ai.copied : t.ask.ai.copy} onClick={() => void navigator.clipboard.writeText(text).then(() => setIsCopied(true), () => {})}>
        <Icon className="size-3.5" />
      </IconButton>
    </div>
  )
}

/** Said before the first question, because the rest of the page sends nothing anywhere. */
export function Notice({ service, pays, onAgree }: { service: string; pays: AiStatus['pays']; onAgree: () => void }) {
  const { ask } = useI18n().t
  return (
    <>
      <Heading>{ask.title}</Heading>
      <p>{ask.sends(service)}</p>
      <div className="flex w-full flex-wrap items-center justify-between gap-2">
        <p className="text-xs text-muted">{pays === 'use' ? ask.perUse : ask.plan}</p>
        <button type="button" className="primary" onClick={onAgree}>{ask.agree}</button>
      </div>
    </>
  )
}
