import { useCallback, useEffect, useRef, useState, type DragEvent } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { UnsavedDialog } from './features/edit/UnsavedDialog'
import { useHistory } from './features/edit/useHistory'
import { StartScreen } from './features/start/StartScreen'
import { Workspace } from './features/workspace/Workspace'
import { useI18n } from './i18n/useI18n'
import { api, errorText } from './lib/api'
import { queries } from './lib/queries'
import type { Doc, Notify, Theme } from './lib/types'
import { Logo } from './ui/Brand'

type Role = 'main' | 'before'
type Toast = { id: number; message: string } & Parameters<Notify>[1]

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
  const [waiting, setWaiting] = useState<File | null>(null)
  const [toast, setToast] = useState<Toast | null>(null)
  const [dropping, setDropping] = useState(false)
  const fileInput = useRef<HTMLInputElement>(null)
  const role = useRef<Role>('main')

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
    mutationFn: async ({ source, as }: { source: File | string; as: Role }) => {
      const next = await (typeof source === 'string' ? api.openSample(source) : api.openFile(source))
      // Read it once now, so a broken file is reported before the current drawing is replaced.
      await client.fetchQuery(queries.inspect(next.id, 'auto')).catch((error: unknown) => {
        api.forget(next.id)
        throw error
      })
      return { next, as }
    },
    onSuccess: ({ next, as }) => {
      changeBefore(as === 'before' ? next : null)
      if (as === 'main') edits.open(next)
    },
    onError: (error) => doc && notify(errorText(error, t), { bad: true }),
  })

  const saveFirst = useMutation({
    mutationFn: edits.save,
    onSuccess: () => openWaiting(),
    onError: (error) => notify(errorText(error, t), { bad: true }),
  })
  const openFile = (file: File, as: Role) => {
    if (as === 'main' && edits.unsaved) setWaiting(file)
    else open.mutate({ source: file, as })
  }
  const openWaiting = () => {
    if (waiting) open.mutate({ source: waiting, as: 'main' })
    setWaiting(null)
  }
  const choose = (as: Role) => {
    role.current = as
    fileInput.current?.click()
  }
  const toggleTheme = () => {
    const next = theme === 'dark' ? 'light' : 'dark'
    localStorage.setItem('maiyulao-theme', next)
    setTheme(next)
  }
  const onDrop = (event: DragEvent) => {
    event.preventDefault()
    setDropping(false)
    const file = event.dataTransfer.files[0]
    if (file) openFile(file, 'main')
  }

  return (
    <div
      className="relative h-full"
      onDragOver={(event) => {
        event.preventDefault()
        if (event.dataTransfer.types.includes('Files')) setDropping(true)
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
          if (file) openFile(file, role.current)
        }}
      />
      {doc && history ? (
        <Workspace
          key={history.root}
          doc={doc}
          edits={edits}
          before={before}
          theme={theme}
          opening={open.isPending}
          notify={notify}
          onTheme={toggleTheme}
          onOpen={() => choose('main')}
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
          onSample={(name) => open.mutate({ source: name, as: 'main' })}
        />
      )}
      {dropping && (
        <div className="pointer-events-none absolute inset-3 z-40 grid place-items-center rounded-xl border-2 border-dashed border-accent bg-accent-soft">
          <p className="floating rounded-lg px-5 py-3 font-semibold text-ink">{t.page.dropToOpen}</p>
        </div>
      )}
      {waiting && doc && (
        <UnsavedDialog
          fileName={doc.name}
          saving={saveFirst.isPending}
          onSave={() => saveFirst.mutate()}
          onDiscard={openWaiting}
          onCancel={() => setWaiting(null)}
        />
      )}
      {toast && (
        <div
          key={toast.id}
          role={toast.bad ? 'alert' : 'status'}
          className="floating rise absolute bottom-28 left-1/2 z-40 flex max-w-[90vw] -translate-x-1/2 items-center gap-3 rounded-lg px-3 py-2"
        >
          <Logo size={22} />
          <p className="font-medium text-ink">{toast.message}</p>
          {toast.action && (
            <button
              type="button"
              className="control outlined px-2.5"
              onClick={() => {
                toast.action?.run()
                setToast(null)
              }}
            >
              {toast.action.label}
            </button>
          )}
        </div>
      )}
    </div>
  )
}
