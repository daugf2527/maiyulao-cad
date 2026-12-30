import { BoxIcon, LayersIcon } from 'lucide-react'
import type { Messages } from '../../i18n/en.ts'

/** A layer or a block that the person put on the question. */
export type Mention = { kind: 'layer' | 'block'; name: string }

export const KIND_ICONS = { layer: LayersIcon, block: BoxIcon }

export const MAX_MENTIONS = 8

export const isSame = (a: Mention, b: Mention) => a.kind === b.kind && a.name === b.name

/** The question as it is sent and shown, with the layers and blocks in front. */
export const withMentions = (text: string, mentions: Mention[], { about, mention }: Messages['ask']) =>
  mentions.length > 0 ? about(mentions.map(({ kind, name }) => mention[kind](name)).join(', ')) + text : text
