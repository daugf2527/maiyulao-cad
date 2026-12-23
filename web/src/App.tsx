import { useCallback, useEffect, useRef, useState, type DragEvent } from 'react'
import { useMutation } from '@tanstack/react-query'
import { StartScreen } from './features/start/StartScreen'
import { Workspace } from './features/workspace/Workspace'
import { useI18n } from './i18n/useI18n'
import { api, errorText } from './lib/api'
import type { Doc, Theme } from './lib/types'
import { Logo } from './ui/Brand'

type Role = 'main' | 'before'
type Toast = { id: number; message: string; bad: boolean }

const firstTheme = (): Theme => {
  const saved = localStorage.getItem('maiyulao-theme')
  if (saved === 'light' || saved === 'dark') return saved
  return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'
}

export default function App() {
  const { t } = useI18n()
  const [theme, setTheme] = useState(firstTheme)
  const [doc, setDoc] = useState<Doc | null>(null)
  const [before, setBefore] = useState<Doc | null>(null)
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

  const notify = useCallback((message: string, bad = false) => setToast({ id: Date.now(), message, bad }), [])

  const open = useMutation({
    mutationFn: async ({ source, as }: { source: File | string; as: Role }) => {
      const next = await (typeof source === 'string' ? api.openSample(source) : api.openFile(source))
      // Read it once now, so a broken file is reported before the current drawing is replaced.
      await api.inspect(next.id, 'auto')
      return { next, as }
    },
    onSuccess: ({ next, as }) => {
      if (as === 'before') {
        setBefore(next)
        return
      }
      setDoc(next)
      setBefore(null)
    },
    onError: (error) => doc && notify(errorText(error, t), true),
  })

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
    if (file) open.mutate({ source: file, as: 'main' })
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
          if (file) open.mutate({ source: file, as: role.current })
        }}
      />
      {doc ? (
        <Workspace
          key={doc.id}
          doc={doc}
          before={before}
          theme={theme}
          opening={open.isPending}
          notify={notify}
          onTheme={toggleTheme}
          onOpen={() => choose('main')}
          onOpenBefore={() => choose('before')}
          onClearBefore={() => setBefore(null)}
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
      {toast && (
        <div
          key={toast.id}
          role={toast.bad ? 'alert' : 'status'}
          className="floating rise absolute bottom-16 left-1/2 z-40 flex max-w-[90vw] -translate-x-1/2 items-center gap-3 rounded-lg px-3 py-2"
        >
          <Logo size={22} />
          <p className="font-medium text-ink">{toast.message}</p>
        </div>
      )}
    </div>
  )
}
