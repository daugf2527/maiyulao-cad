import { useState } from 'react'
import { BotIcon } from 'lucide-react'
import claude from '../../assets/ai/claude.svg?raw'
import { useI18n } from '../../i18n/useI18n'
import { fluidHeight } from '../../ui/fluidHeight'
import { Menu } from '../../ui/Menu'
import { Caution, Problem } from '../../ui/Status'
import { SetUp, SignInChoice } from './SetUp'
import type { SigningIn } from './useSignIn'
import { useStatus } from './useStatus'

const PROGRAM = 'Claude Code'

/**
 * The AI program of the person and its sign-in. In the open sidebar it is a row at the bottom, and without the sidebar
 * an icon in the header.
 */
export function AiMenu({ signIn, enabled, asRow }: { signIn: SigningIn; enabled: boolean; asRow?: boolean }) {
  const { ai } = useI18n().t.ask
  const { data: status, dataUpdatedAt, error, isFetching, refetch } = useStatus({ enabled })
  const check = () => void refetch()
  const state = signIn.way ? 'waiting' : status?.state
  const dot = state && <span className={`${asRow ? '' : 'absolute top-1 right-1'} size-1.5 shrink-0 rounded-full ${state === 'ready' ? 'bg-good' : state === 'missing' ? 'bg-muted' : 'bg-accent'}`} />
  // The bot stands for any AI. As soon as one can answer, the icon of its model says which. In the header it has no colour, like the icons beside it.
  const isReady = status?.state === 'ready'
  const icon = (
    <span className="turning shrink-0 place-items-center" aria-hidden="true">
      <BotIcon data-off={isReady || undefined} className="size-3.5" />
      <span data-off={!isReady || undefined} className={`ai-icon ${asRow ? 'text-claude' : ''}`} dangerouslySetInnerHTML={{ __html: claude }} />
    </span>
  )
  const label = state ? ai.label(PROGRAM, ai.states[state]) : PROGRAM
  return (
    <Menu
      dialog
      up={asRow}
      align={asRow ? 'left' : 'right'}
      label={label}
      buttonClass={asRow ? 'row px-2 text-ink' : 'control relative'}
      menuClass={asRow ? 'w-full' : 'w-64'}
      button={asRow ? (
        <>
          {icon}
          <span className="min-w-0 flex-1 truncate text-left font-medium">{PROGRAM}</span>
          {dot}
          {state && <span className="text-xs text-muted">{ai.states[state]}</span>}
        </>
      ) : (
        <>
          {icon}
          {!isReady && dot}
        </>
      )}
    >
      <div ref={fluidHeight} className="flex flex-col items-start gap-2 p-2">
        {error ? <Problem error={error} onRetry={check} />
        : !status ? <p role="status" className="text-muted">{ai.checking}</p>
        : status.state !== 'ready' ? <SetUp state={status.state} signIn={signIn} checking={isFetching} onCheck={check} />
        : <Ready key={dataUpdatedAt} runsOn={status.runsOn} pays={status.pays} signIn={signIn} />}
      </div>
    </Menu>
  )
}

/** What went wrong stays until the person has seen it, also when the menu was closed. */
function Ready({ runsOn, pays, signIn }: { runsOn?: string; pays?: 'plan' | 'use'; signIn: SigningIn }) {
  const { t } = useI18n()
  const { ai } = t.ask
  const [isChanging, setIsChanging] = useState(false)
  if (isChanging || signIn.way || signIn.problem !== undefined) {
    const goBack = () => {
      signIn.cancel()
      setIsChanging(false)
    }
    return (
      <>
        <SignInChoice title={ai.changeSignIn} signIn={signIn}><Caution>{ai.everywhere}</Caution></SignInChoice>
        {!signIn.way && <button type="button" className="control outlined px-2.5" onClick={goBack}>{t.common.cancel}</button>}
      </>
    )
  }
  const account = runsOn ?? (pays && ai.ways[pays === 'plan' ? 'plan' : 'console'].name)
  return (
    <>
      <h2 className="font-semibold text-ink">{PROGRAM}</h2>
      <p className="text-xs text-muted">{account ? ai.readyWith(account) : ai.states.ready}</p>
      {!runsOn && <button type="button" className="control outlined px-2.5" onClick={() => setIsChanging(true)}>{ai.changeSignIn}</button>}
    </>
  )
}
