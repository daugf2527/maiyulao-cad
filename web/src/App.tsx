import { useCallback, useEffect, useRef, useState, type DragEvent } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { UnsavedDialog } from './features/edit/UnsavedDialog'
import { useHistory } from './features/edit/useHistory'
import { useSignIn } from './features/ask/useSignIn'
import { StartScreen } from './features/start/StartScreen'
import { Workspace } from './features/workspace/Workspace'
import type { NewUnits } from '../shared/blankSheet'
import { useI18n } from './i18n/useI18n'
import { api, errorText } from './lib/api'
import { inspectOpening } from './lib/queries'
import type { Doc, Notify, Theme, ToastMessage } from './lib/types'
import { ErrorBoundary } from './ui/Status'
import { Toast } from './ui/Toast'
import { Tooltip } from './ui/Tooltip'

type Role = 'main' | 'before'
/** Where a drawing comes from. */
type Source = { file: File } | { sample: string } | { units: NewUnits } | { preloaded: Doc }

const firstTheme = (): Theme => {
  const saved = localStorage.getItem('maiyulao-theme')
  if (saved === 'light' || saved === 'dark') return saved
  return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'
}

export default function App() {
  const { t } = useI18n()
  const [theme, setTheme] = useState(firstTheme)
  const client = useQueryClient()
  const edits = useHistory()
  const { history, doc } = edits
  const [before, setBefore] = useState<Doc | null>(null)
  /** A drawing that waits until the person has decided about unsaved changes. */
  const [waiting, setWaiting] = useState<Source | null>(null)
  const [toast, setToast] = useState<(ToastMessage & { id: number }) | null>(null)
  const [dropping, setDropping] = useState(false)
  const fileInput = useRef<HTMLInputElement>(null)
  const role = useRef<Role>('main')
  /** What the AI drew is lost with the drawing, so the person decides about it first. */
  const mayLeave = useRef<() => boolean>(null)

  useEffect(() => {
    document.documentElement.dataset.theme = theme
  }, [theme])

  useEffect(() => {
    if (!toast) return
    const timer = setTimeout(() => setToast(null), toast.bad ? 7000 : 3500)
    return () => clearTimeout(timer)
  }, [toast])

  const notify = useCallback<Notify>((message, options) => setToast({ id: Date.now(), message, ...options }), [])

  const changeBefore = (next: Doc | null) => {
    if (before) api.forget(before.id)
    setBefore(next)
  }
  const open = useMutation({
    mutationFn: async ({ source, as }: { source: Source; as: Role }) => {
      const unchanged = edits.checkpoint()
      const preloaded = 'preloaded' in source
      const next = preloaded
        ? source.preloaded
        : await ('file' in source ? api.openFile(source.file) : 'units' in source ? api.newDrawing(source.units) : api.openSample(source.sample))
      // Read it once now, so a broken file is reported before the current drawing is replaced.
      // No early picture of a new drawing: the render has none for an empty sheet unless it is asked for Model by name.
      await inspectOpening(client, next.id, as === 'main' && !('units' in source) ? theme : undefined).catch((error: unknown) => {
        if (!preloaded) api.forget(next.id)
        throw error
      })
      return { next, as, source, unchanged }
    },
    onSuccess: ({ next, as, source, unchanged }) => {
      // Loading a file can take long enough for another edit.
      if (as === 'main' && !unchanged()) {
        void client.cancelQueries({ queryKey: ['first-picture', next.id] })
        if (!('preloaded' in source)) api.forget(next.id)
        setWaiting(source)
        return
      }
      // The AI can also have begun to draw in the meantime.
      if (as === 'main' && !(mayLeave.current?.() ?? true)) {
        void client.cancelQueries({ queryKey: ['first-picture', next.id] })
        if (!('preloaded' in source)) api.forget(next.id)
        return
      }
      changeBefore(as === 'before' ? next : null)
      if (as === 'main') edits.open(next)
    },
    onError: (error) => doc && notify(errorText(error, t), { bad: true }),
  })

  const sessionChecked = useRef(false)
  const canRestore = useRef(true)
  const openDoc = open.mutate

  useEffect(() => {
    canRestore.current = doc === null && !open.isPending
  }, [doc, open.isPending])

  useEffect(() => {
    if (sessionChecked.current || doc !== null || open.isPending) return
    sessionChecked.current = true
    void api.session().then((preloaded) => {
      if (preloaded && canRestore.current) {
        openDoc({ source: { preloaded }, as: 'main' })
      }
    }).catch(() => {})
  }, [doc, open.isPending, openDoc])

  const saveFirst = useMutation({
    mutationFn: () => edits.save(),
    onSuccess: () => openWaiting(),
    onError: (error) => notify(errorText(error, t), { bad: true }),
  })
  const canOpen = (as: Role) => as === 'before' || (mayLeave.current?.() ?? true)
  const openNext = (source: Source, as: Role = 'main') => {
    if (!canOpen(as)) return
    if (as === 'main' && edits.unsaved) setWaiting(source)
    else open.mutate({ source, as })
  }
  const onNew = (units: NewUnits) => openNext({ units })
  const openWaiting = () => {
    if (waiting && canOpen('main')) open.mutate({ source: waiting, as: 'main' })
    setWaiting(null)
  }
  const choose = (as: Role) => {
    if (!canOpen(as)) return
    role.current = as
    fileInput.current?.click()
  }
  const signIn = useSignIn()
  const toggleTheme = () => {
    const next = theme === 'dark' ? 'light' : 'dark'
    localStorage.setItem('maiyulao-theme', next)
    setTheme(next)
  }
  const onDrop = (event: DragEvent) => {
    event.preventDefault()
    setDropping(false)
    const file = event.dataTransfer.files[0]
    if (file) openNext({ file })
  }

  return (
    <div
      className="relative h-full"
      onDragOver={(event) => {
        event.preventDefault()
        // The chat takes files too, and shows so itself.
        const isOnChat = event.target instanceof Element && event.target.closest('[data-takes-files]') !== null
        setDropping(event.dataTransfer.types.includes('Files') && !isOnChat)
      }}
      onDragLeave={(event) => !event.currentTarget.contains(event.relatedTarget as Node | null) && setDropping(false)}
      onDrop={onDrop}
    >
      <input
        ref={fileInput}
        type="file"
        accept=".dwg,.dxf"
        hidden
        onChange={(event) => {
          const file = event.target.files?.[0]
          event.target.value = ''
          if (file) openNext({ file }, role.current)
        }}
      />
      <ErrorBoundary resetKey={doc?.id ?? 'start'}>
        {doc && history ? (
          <Workspace
            key={history.root}
            doc={doc}
            edits={edits}
            before={before}
            theme={theme}
            opening={open.isPending}
            mayLeave={mayLeave}
            signIn={signIn}
            notify={notify}
            toast={toast && <Toast key={toast.id} {...toast} onClose={() => setToast(null)} />}
            onTheme={toggleTheme}
            onOpen={() => choose('main')}
            onNew={onNew}
            onOpenBefore={() => choose('before')}
            onClearBefore={() => changeBefore(null)}
          />
        ) : (
          <StartScreen
            theme={theme}
            opening={open.isPending}
            error={open.error}
            onTheme={toggleTheme}
            onChoose={() => choose('main')}
            onNew={onNew}
            onSample={(sample) => openNext({ sample })}
          />
        )}
      </ErrorBoundary>
      {dropping && (
        <div className="pointer-events-none absolute inset-3 z-40 grid place-items-center rounded-xl border-2 border-dashed border-accent bg-accent-soft">
          <p className="floating rounded-lg px-5 py-3 font-semibold text-ink">{t.page.dropToOpen}</p>
        </div>
      )}
      {waiting && doc && (
        <UnsavedDialog
          fileName={doc.name}
          isNew={doc.isNew}
          saving={saveFirst.isPending}
          onSave={() => saveFirst.mutate()}
          onDiscard={openWaiting}
          onCancel={() => setWaiting(null)}
        />
      )}
      <Tooltip />
    </div>
  )
}
