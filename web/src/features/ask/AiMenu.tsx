import { useState, type KeyboardEvent } from 'react'
import { BotIcon, CheckIcon, SparklesIcon } from 'lucide-react'
import type { ProgramId, ProgramStatus } from '../../../shared/chat'
import claude from '../../assets/ai/claude.svg?raw'
import { forProgram } from '../../i18n/forProgram'
import { useI18n } from '../../i18n/useI18n'
import { fluidHeight } from '../../ui/fluidSize'
import { Menu } from '../../ui/Menu'
import { Caution, Problem } from '../../ui/Status'
import { activeProgramStatus, otherProgram } from './modelChoice'
import { SetUp, SignInChoice } from './SetUp'
import { choose, useChatNow } from './switching'
import { useSettings } from './useSettings'
import type { SigningIn } from './useSignIn'
import { useStatus } from './useStatus'

const dotColor = (state: ProgramStatus['state'] | 'waiting') =>
  state === 'ready' ? 'bg-good' : state === 'missing' || state === 'unchecked' ? 'bg-muted' : 'bg-accent'

/**
 * The AI program of the person and its sign-in. In the open sidebar it is a row at the bottom, and without the sidebar
 * an icon in the header.
 */
export function AiMenu({ signIn, enabled, asRow }: { signIn: SigningIn; enabled: boolean; asRow?: boolean }) {
  const { ai } = useI18n().t.ask
  const [wasOpened, setWasOpened] = useState(false)
  const { data: status, dataUpdatedAt, error, isFetching, refetch: check } = useStatus({ enabled, checks: wasOpened })
  const { settings, change } = useSettings(() => {})
  const { program: ofChat, locked } = useChatNow()
  const active = activeProgramStatus(status, ofChat ?? settings.program)
  const programs = status?.programs ?? []
  const otherReady = otherProgram(programs, active)
  const isWaiting = signIn.way !== undefined && (signIn.program === undefined || signIn.program === active.id)
  const state = isWaiting ? 'waiting' : status ? active.state : undefined
  const dot = state && <span className={`${asRow ? '' : 'absolute top-1 right-1'} size-1.5 shrink-0 rounded-full ${dotColor(state)}`} />
  // The bot stands for any AI. As soon as one can answer, the icon of its program says which. In the header it has no colour, like the icons beside it.
  const isReady = status !== undefined && active.state === 'ready'
  const programIcon = active.id === 'agy'
    ? <SparklesIcon data-off={!isReady || undefined} className={`size-3.5 ${asRow ? 'text-accent-ink' : ''}`} />
    : <span data-off={!isReady || undefined} className={`ai-icon ${asRow ? 'text-claude' : ''}`} dangerouslySetInnerHTML={{ __html: claude }} />
  const icon = (
    <span className="turning shrink-0 place-items-center" aria-hidden="true">
      <BotIcon data-off={isReady || undefined} className="size-3.5" />
      {programIcon}
    </span>
  )
  const label = state ? ai.label(active.name, ai.states[state]) : active.name
  const switchProgram = (id: ProgramId) => {
    change({ program: id })
    choose(id)
  }
  /** One stop for Tab, and the arrows choose, as in a group of radios. */
  const onRadioKey = (event: KeyboardEvent<HTMLElement>) => {
    const way = event.key === 'ArrowDown' || event.key === 'ArrowRight' ? 1 : event.key === 'ArrowUp' || event.key === 'ArrowLeft' ? -1 : 0
    if (way === 0 || locked !== undefined) return
    // The menu would move on by itself too.
    event.preventDefault()
    event.stopPropagation()
    const to = (programs.findIndex(({ id }) => id === active.id) + way + programs.length) % programs.length
    event.currentTarget.querySelectorAll<HTMLElement>('[role="radio"]')[to]?.focus()
    switchProgram(programs[to]!.id)
  }
  return (
    <Menu
      dialog
      onOpen={() => setWasOpened(true)}
      up={asRow}
      align={asRow ? 'left' : 'right'}
      label={label}
      buttonClass={asRow ? 'row px-2 text-ink' : 'control relative'}
      menuClass={asRow ? 'w-full' : 'w-64'}
      button={asRow ? (
        <>
          {icon}
          <span className="min-w-0 flex-1 truncate text-left font-medium">{active.name}</span>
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
        {programs.length > 1 && (
          <div className="flex w-full flex-col gap-0.5 border-b border-line pb-2" role="radiogroup" aria-label={ai.programs} onKeyDown={onRadioKey}>
            {programs.map((one) => {
              const isSelected = one.id === active.id
              return (
                <button
                  key={one.id}
                  type="button"
                  role="radio"
                  aria-checked={isSelected}
                  tabIndex={isSelected ? 0 : -1}
                  disabled={locked !== undefined}
                  className={`row w-full px-2 text-xs ${isSelected ? 'bg-accent-soft text-accent-ink' : 'text-ink'}`}
                  onClick={() => switchProgram(one.id)}
                >
                  <span className={`size-1.5 shrink-0 rounded-full ${dotColor(one.state)}`} />
                  <span className="min-w-0 flex-1 truncate text-left font-medium">{one.name}</span>
                  <span className="text-[11px] text-muted">{ai.states[one.state]}</span>
                  {isSelected && <CheckIcon className="size-3 shrink-0" aria-hidden="true" />}
                </button>
              )
            })}
            {locked && <p role="status" className="px-2 text-[11px] text-muted">{ai.locked[locked]}</p>}
          </div>
        )}
        {error ? <Problem error={error} onRetry={check} />
        : !status ? <p role="status" className="text-muted">{ai.checking}</p>
        : active.state !== 'ready' ? (
          <SetUp
            state={active.state}
            program={active.id}
            signIn={signIn}
            checking={isFetching}
            onCheck={check}
            otherReady={otherReady}
            onSwitch={switchProgram}
          />
        )
        : <Ready key={`${active.id}-${dataUpdatedAt}`} program={active} signIn={signIn} />}
      </div>
    </Menu>
  )
}

/** What went wrong stays until the person has seen it, also when the menu was closed. */
function Ready({ program, signIn }: { program: ProgramStatus; signIn: SigningIn }) {
  const { t } = useI18n()
  const { ai } = forProgram(t, program.id).ask
  const [isChanging, setIsChanging] = useState(false)
  const { id, name, runsOn, pays } = program
  const isWaiting = signIn.way !== undefined && (signIn.program === undefined || signIn.program === id)
  if (isChanging || isWaiting || (signIn.problem !== undefined && (signIn.program === undefined || signIn.program === id))) {
    const goBack = () => {
      signIn.cancel()
      setIsChanging(false)
    }
    return (
      <>
        <SignInChoice title={ai.changeSignIn} program={id} signIn={signIn}><Caution>{ai.everywhere}</Caution></SignInChoice>
        {!signIn.way && <button type="button" className="control outlined px-2.5" onClick={goBack}>{t.common.cancel}</button>}
      </>
    )
  }
  const account = runsOn ?? (id === 'agy' ? ai.ways.google.name : pays && ai.ways[pays === 'plan' ? 'plan' : 'console'].name)
  return (
    <>
      <h2 className="font-semibold text-ink">{name}</h2>
      <p className="text-xs text-muted">{account ? ai.readyWith(account) : ai.states.ready}</p>
      {!runsOn && <button type="button" className="control outlined px-2.5" onClick={() => setIsChanging(true)}>{ai.changeSignIn}</button>}
    </>
  )
}
