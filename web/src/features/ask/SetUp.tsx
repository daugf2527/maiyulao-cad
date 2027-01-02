import type { ReactNode } from 'react'
import { LoaderCircleIcon } from 'lucide-react'
import { AI_NAMES, type AiStatus, type ProgramId, type ProgramStatus, type SignIn } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'
import { errorText } from '../../lib/api'
import { CopyButton } from '../../ui/CopyButton'
import { takeLostKeyboard } from './keyboard'
import { useChatNow } from './switching'
import type { SigningIn } from './useSignIn'

const GUIDES: Record<ProgramId, string> = {
  claude: 'https://code.claude.com/docs/en/setup',
  agy: 'https://antigravity.google/docs/getting-started?tab=cli',
}

const WAYS_FOR: Record<ProgramId, readonly SignIn[]> = {
  claude: ['plan', 'console'],
  agy: ['google'],
}

const COMMANDS: Record<SignIn, string> = {
  plan: 'claude auth login',
  console: 'claude auth login --console',
  google: 'agy acp --login',
}

const Heading = ({ children }: { children: ReactNode }) => <h2 className="font-semibold text-ink">{children}</h2>

type Props = {
  state: Exclude<AiStatus['state'], 'ready'>
  program?: ProgramId
  signIn: SigningIn
  checking: boolean
  onCheck: () => void
  otherReady?: ProgramStatus
  onSwitch?: (program: ProgramId) => void
}

/** There is no AI that can answer yet. */
export function SetUp({ state, program = 'claude', signIn, checking, onCheck, otherReady, onSwitch }: Props) {
  const { t } = useI18n()
  const { ai } = t.ask
  const name = AI_NAMES[program].long
  const { locked } = useChatNow()
  const switchOther = otherReady && onSwitch && (
    <>
      <button type="button" className="control outlined px-2.5" disabled={locked !== undefined} onClick={() => onSwitch(otherReady.id)}>
        {ai.useOther(otherReady.name)}
      </button>
      {locked && <p className="text-xs text-muted">{ai.locked[locked]}</p>}
    </>
  )
  const again = <button type="button" className="control outlined px-2.5" onClick={() => !checking && onCheck()}>{checking ? ai.checking : ai.checkAgain}</button>
  if (state === 'unchecked') {
    return (
      <>
        <p role="status" className="text-muted">{ai.checking}</p>
        {switchOther}
      </>
    )
  }
  if (state === 'failed' || state === 'old' || state === 'new') {
    return (
      <>
        <Heading>{state === 'old' ? ai.tooOld(name) : state === 'new' ? ai.tooNew(name) : ai.noAnswer(name)}</Heading>
        <p>{state === 'old' ? ai.howToUpdate : state === 'new' ? t.errors.AI_TOO_NEW : ai.checkConnection}</p>
        <div className="flex flex-wrap gap-2">
          {state === 'old' && <a className="primary" href={GUIDES[program]} target="_blank" rel="noreferrer">{ai.states.old}</a>}
          {again}
          {switchOther}
        </div>
      </>
    )
  }
  if (state === 'signed-out') {
    return (
      <>
        <SignInChoice title={ai.signedOutProgram(name)} program={program} signIn={signIn} />
        {switchOther}
      </>
    )
  }
  return (
    <>
      <Heading>{ai.missingProgram(name)}</Heading>
      <p>{ai.howToInstall}</p>
      <div className="flex flex-wrap gap-2">
        <a className="primary" href={GUIDES[program]} target="_blank" rel="noreferrer">{ai.install}</a>
        {again}
        {switchOther}
      </div>
    </>
  )
}

/** Opens the AI program's own sign-in page in the browser. The web UI never sees a password or API key. */
export function SignInChoice({
  title,
  program = 'claude',
  signIn: { way, program: signInProgram, problem, start, cancel },
  children,
}: {
  title: string
  program?: ProgramId
  signIn: SigningIn
  children?: ReactNode
}) {
  const { t } = useI18n()
  const { ai } = t.ask
  const forThis = !signInProgram || signInProgram === program
  if (way && forThis) {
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
      {forThis && problem !== undefined && <p role="alert" className="text-xs text-bad">{errorText(problem, t)}</p>}
      <div className="flex w-full flex-col gap-1.5">
        {WAYS_FOR[program].map((one) => (
          <button key={one} type="button" className="card flex flex-col rounded-md px-2.5 py-1.5 text-left" onClick={() => start(one, program)}>
            <span className="font-medium text-ink">{ai.ways[one].name}</span>
            <span className="text-xs text-muted">{ai.ways[one].detail}</span>
          </button>
        ))}
      </div>
    </>
  )
}

const Command = ({ text }: { text: string }) => (
  <div className="flex w-full items-center gap-1 rounded-md bg-track pl-2">
    <code tabIndex={0} className="min-w-0 flex-1 overflow-x-auto font-mono text-xs whitespace-nowrap text-ink select-all">{text}</code>
    <CopyButton text={text} />
  </div>
)

/** Said before the first question, because the rest of the page sends nothing anywhere. */
export function Notice({ service, program = 'claude', pays, onAgree }: { service: string; program?: ProgramId; pays: AiStatus['pays']; onAgree: () => void }) {
  const { ask } = useI18n().t
  const note = program === 'agy' ? ask.agyPlan : pays === 'use' ? ask.perUse : ask.plan
  return (
    <>
      <Heading>{ask.title}</Heading>
      <p>{ask.sends(service)}</p>
      <div className="flex w-full flex-wrap items-center justify-between gap-2">
        <p className="text-xs text-muted">{note}</p>
        <button type="button" className="primary" onClick={onAgree}>{ask.agree}</button>
      </div>
    </>
  )
}
