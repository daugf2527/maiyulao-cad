import { queryOptions } from '@tanstack/react-query'
import { api } from './api'
import type { Theme } from './types'

/** Every question the page asks, in one place, so two parts of the page never ask the same thing twice. */
export const queries = {
  samples: () => queryOptions({ queryKey: ['samples'], queryFn: api.samples }),
  inspect: (id: string, layout: string) =>
    queryOptions({ queryKey: ['inspect', id, layout], queryFn: () => api.inspect(id, layout) }),
  drawing: (id: string, layout: string, theme: Theme) =>
    queryOptions({ queryKey: ['drawing', id, layout, theme], queryFn: () => api.drawing(id, layout, theme) }),
  layers: (id: string, layout: string) =>
    queryOptions({ queryKey: ['layers', id, layout], queryFn: () => api.layers(id, layout) }),
  measure: (id: string, layout: string) =>
    queryOptions({ queryKey: ['measure', id, layout], queryFn: () => api.measure(id, layout) }),
  rooms: (id: string, layout: string) =>
    queryOptions({ queryKey: ['rooms', id, layout], queryFn: () => api.rooms(id, layout) }),
  audit: (id: string, layout: string) =>
    queryOptions({ queryKey: ['audit', id, layout], queryFn: () => api.audit(id, layout) }),
  instances: (id: string, layout: string, block: string) =>
    queryOptions({ queryKey: ['instances', id, layout, block], queryFn: () => api.instances(id, layout, block) }),
  snap: (id: string, layout: string) =>
    queryOptions({ queryKey: ['snap', id, layout], queryFn: () => api.snap(id, layout) }),
  search: (id: string, layout: string, text: string) =>
    queryOptions({ queryKey: ['search', id, layout, text], queryFn: ({ signal }) => api.search(id, layout, text, signal) }),
  diff: (before: string, after: string, layout: string) =>
    queryOptions({ queryKey: ['diff', before, after, layout], queryFn: () => api.diff(before, after, layout) }),
}
