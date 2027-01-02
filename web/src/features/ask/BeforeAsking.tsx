import type { ProgramId, ProgramStatus } from '../../../shared/chat'
import { Problem } from '../../ui/Status'
import { otherProgram } from './modelChoice'
import { Notice, SetUp } from './SetUp'
import type { SigningIn } from './useSignIn'
import type { useStatus } from './useStatus'

type Props = {
  status: ReturnType<typeof useStatus>
  active: ProgramStatus
  service: string
  signIn: SigningIn
  onSwitch: (program: ProgramId) => void
  onAgree: () => void
}

/** What has to be done before the first question. */
export function BeforeAsking({ status, active, service, signIn, onSwitch, onAgree }: Props) {
  if (status.isError) return <Problem error={status.error} onRetry={status.refetch} />
  if (active.state === 'ready') return <Notice service={service} program={active.id} pays={active.pays} onAgree={onAgree} />
  return (
    <SetUp
      state={active.state}
      program={active.id}
      signIn={signIn}
      checking={status.isFetching}
      onCheck={status.refetch}
      otherReady={otherProgram(status.data?.programs, active)}
      onSwitch={onSwitch}
    />
  )
}
