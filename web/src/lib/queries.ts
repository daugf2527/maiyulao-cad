import { keepPreviousData, queryOptions, type Query, type QueryClient } from '@tanstack/react-query'
import type { ProgramId } from '../../shared/chat.ts'
import { api } from './api.ts'
import type { Theme } from './types.ts'

/**
 * An edit makes a new version with a new id. Until its answer arrives, keep showing the answer for the
 * same sheet of the version before it, so nothing on the page flashes.
 */
const keepSheet = (layout: string) => <T>(last: T | undefined, query?: Query<T, Error, T, string[]>) =>
  query?.queryKey[2] === layout ? last : undefined

/** Pictures and snap points can be many megabytes, and every edit makes new ones. Forget unused ones quickly. */
const HEAVY_MS = 30_000
/** Asking starts the AI program for a moment, so opening and closing the chat does not ask each time. */
const AI_MS = 60_000

/** One question about one sheet of one version. */
const aboutSheet = <T>(name: string, ask: (id: string, layout: string, signal: AbortSignal) => Promise<T>) =>
  (id: string, layout: string) =>
    queryOptions({
      queryKey: [name, id, layout],
      queryFn: ({ signal }) => ask(id, layout, signal),
      placeholderData: keepSheet(layout),
    })

/**
 * Every question the page asks, in one place, so two parts of the page never ask the same thing twice.
 * The signal stops the CLI when nobody waits for the answer any more.
 */
export const queries = {
  /**
   * Whether there is an AI that can answer. The person may install it or sign in somewhere else, so it asks again when
   * they come back to the page.
   */
  assistant: (program?: ProgramId) =>
    queryOptions({
      queryKey: program ? ['assistant', program] : ['assistant'],
      queryFn: () => api.assistant(program),
      staleTime: AI_MS,
      refetchOnWindowFocus: ({ state }) => (state.data?.state === 'ready' ? false : 'always'),
    }),
  aiSettings: () => queryOptions({ queryKey: ['ai-settings'], queryFn: api.settings }),
  samples: () => queryOptions({ queryKey: ['samples'], queryFn: api.samples }),
  inspect: aboutSheet('inspect', api.inspect),
  inspectInfo: aboutSheet('inspect-info', api.inspectInfo),
  layers: aboutSheet('layers', api.layers),
  measure: (id: string, layout: string, fast = false) =>
    queryOptions({
      queryKey: fast ? ['measure', id, layout, 'fast'] : ['measure', id, layout],
      queryFn: ({ signal }) => api.measure(id, layout, signal, fast),
      placeholderData: keepSheet(layout),
    }),
  rooms: aboutSheet('rooms', api.rooms),
  audit: aboutSheet('audit', api.audit),
  drawing: (id: string, layout: string, theme: Theme, allowBinary = true) =>
    queryOptions({
      queryKey: allowBinary ? ['drawing', id, layout, theme] : ['drawing', id, layout, theme, 'svg'],
      queryFn: async ({ client, queryKey, signal }) => {
        if (!allowBinary) return api.drawing(id, layout, theme, signal, false)
        const auto = firstPicture(id, theme)
        const opening = client.getQueryData(queries.inspect(id, 'auto').queryKey)
        // The theme can change even before the first sheet mounts.
        void client.cancelQueries({ queryKey: ['first-picture', id], predicate: (q) => q.queryKey[2] !== theme })
        if (layout === opening?.inspect.active_layout && client.getQueryState(auto.queryKey)?.fetchStatus === 'fetching') {
          // Strict Mode immediately resubscribes. Only stop the render if the sheet really went away.
          signal.addEventListener('abort', () => queueMicrotask(() => {
            if (!client.isFetching({ queryKey })) void client.cancelQueries({ queryKey: auto.queryKey })
          }), { once: true })
          await client.prefetchQuery(auto)
          signal.throwIfAborted()
        }
        const cached = client.getQueryData(auto.queryKey)
        // Retry after a bad SVG must ask for a new picture.
        if (cached?.layout === layout && !client.getQueryData(queryKey)) {
          client.removeQueries({ queryKey: auto.queryKey, exact: true })
          return cached
        }
        return api.drawing(id, layout, theme, signal)
      },
      placeholderData: keepSheet(layout),
      gcTime: HEAVY_MS,
    }),
  /** An edit never adds or removes a layer, so the first version answers for all of them. */
  layerTable: (id: string) => queryOptions({ queryKey: ['layer-table', id], queryFn: ({ signal }) => api.layerTable(id, signal) }),
  /** Document-level line types, dim styles, and display flags without scanning entities. */
  propertiesMeta: (id: string) =>
    queryOptions({ queryKey: ['properties-meta', id], queryFn: ({ signal }) => api.properties(id, 'Model', signal, []) }),
  /** What an edit sets is known at once, so the answer about an older version is good enough until this one is there. */
  properties: (id: string, layout = 'Model', handles?: string[]) =>
    queryOptions({
      queryKey: handles ? ['properties-sel', id, layout, handles.join(',')] : ['properties', id, layout],
      queryFn: ({ signal }) => api.properties(id, layout, signal, handles),
      placeholderData: keepPreviousData,
    }),
  /** Sheet-wide binary picking index loaded once into `pickWorker`. */
  pick: (id: string, layout: string) =>
    queryOptions({
      queryKey: ['pick', id, layout],
      queryFn: ({ signal }) => api.pick(id, layout, signal),
      placeholderData: keepSheet(layout),
      gcTime: HEAVY_MS,
    }),
  // Old marks would be in the wrong place after an edit, so this one starts empty.
  instances: (id: string, layout: string, block: string) =>
    queryOptions({ queryKey: ['instances', id, layout, block], queryFn: ({ signal }) => api.instances(id, layout, block, signal) }),
  /** The answer says which version it is about. The page can go on with an older one when things were only added. */
  snap: (id: string, layout: string) =>
    queryOptions({
      queryKey: ['snap', id, layout],
      queryFn: async ({ signal }) => ({ id, geometry: await api.snap(id, layout, signal) }),
      placeholderData: keepSheet(layout),
      gcTime: HEAVY_MS,
    }),
  search: (id: string, layout: string, text: string) =>
    queryOptions({ queryKey: ['search', id, layout, text], queryFn: ({ signal }) => api.search(id, layout, text, signal) }),
  diff: (before: string, after: string, layout: string) =>
    queryOptions({ queryKey: ['diff', before, after, layout], queryFn: ({ signal }) => api.diff(before, after, layout, signal) }),
}

/** Render while checking the file. Only the main drawing opens on the CLI's automatic sheet. */
const firstPicture = (id: string, theme: Theme) => queryOptions({
  queryKey: ['first-picture', id, theme],
  queryFn: ({ signal }) => api.drawing(id, 'auto', theme, signal),
  gcTime: HEAVY_MS,
})

export async function inspectOpening(client: QueryClient, id: string, theme?: Theme) {
  if (theme) void client.prefetchQuery(firstPicture(id, theme))
  return client.fetchQuery(queries.inspect(id, 'auto')).catch((error: unknown) => {
    if (theme) void client.cancelQueries({ queryKey: firstPicture(id, theme).queryKey })
    throw error
  })
}
