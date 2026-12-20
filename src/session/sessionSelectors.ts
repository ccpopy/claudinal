import { isAuthoredUserMessage } from "@/lib/messageOrigin"
import type { SessionMeta } from "@/lib/ipc"
import { init as reducerInit } from "@/lib/reducer"
import type { Project } from "@/lib/projects"
import type { UISystemInit } from "@/types/ui"
import { getGeneratedSessionTitle, getSessionTitle } from "@/lib/sessionTitles"
import { cleanSessionTitleText, sessionGeneratedTitle } from "@/lib/sessionDisplayTitle"
import { findFirstTurnFailedMessageId, hasResumableUiConversationContext } from "@/lib/failedSessionCleanup"
import type { SentInput } from "@/session/types"

export function chatTitle(
  state: ReturnType<typeof reducerInit>,
  project: Project,
  jsonlSessionId: string | null,
  sessionMeta: SessionMeta | null
): string {
  if (jsonlSessionId) {
    const custom = getSessionTitle(jsonlSessionId) || getGeneratedSessionTitle(jsonlSessionId, project.cwd)
    if (custom) return custom
    if (sessionMeta?.id === jsonlSessionId) {
      const generated = sessionGeneratedTitle(sessionMeta)
      if (generated) return generated
    }
  }
  for (const e of state.entries) {
    if (e.kind === "message" && e.role === "user") {
      for (const b of e.blocks) {
        if (b.type !== "text") continue
        const title = cleanSessionTitleText(b.text, 80)
        if (title) return title
      }
    }
  }
  return `${project.name} · 新对话`
}

export function findInitSessionId(
  state: ReturnType<typeof reducerInit>
): string | null {
  for (let index = state.entries.length - 1; index >= 0; index--) {
    const entry = state.entries[index]
    if (entry.kind === "system_init" && entry.sessionId) return entry.sessionId
  }
  return null
}

export function latestSessionInit(state: ReturnType<typeof reducerInit>): UISystemInit | undefined {
  for (let i = state.entries.length - 1; i >= 0; i--) {
    const entry = state.entries[i]
    if (entry.kind === "system_init") return entry
  }
}

export function countDiffFiles(
  entries: ReturnType<typeof reducerInit>["entries"]
): number {
  const set = new Set<string>()
  for (const e of entries) {
    if (e.kind !== "message" || e.role !== "user") continue
    for (const b of e.blocks) {
      if (b.type !== "tool_result") continue
      const tur = b.toolUseResult as
        | { type?: string; filePath?: string }
        | undefined
      if (!tur || !tur.filePath) continue
      if (tur.type === "create" || tur.type === "update") set.add(tur.filePath)
    }
  }
  return set.size
}

export function collectFailedRetryableMessageIds(
  entries: ReturnType<typeof reducerInit>["entries"],
  sentInputs: ReadonlyMap<string, SentInput>
): Set<string> {
  const ids = new Set<string>()
  let currentUserId: string | null = null
  for (const entry of entries) {
    if (isAuthoredUserMessage(entry)) {
      currentUserId = sentInputs.has(entry.id) ? entry.id : null
      continue
    }
    if (entry.kind !== "result") continue
    if (
      entry.isError &&
      entry.terminalReason !== "interrupted" &&
      currentUserId
    ) {
      ids.add(currentUserId)
    }
    currentUserId = null
  }
  if (
    entries.some(
      (entry) =>
        entry.kind === "result" &&
        entry.isError &&
        entry.terminalReason !== "interrupted"
    )
  ) {
    const firstTurnId = findFirstTurnFailedMessageId(entries, { get: (id) => {
      if (!sentInputs.has(id)) return undefined
      const message = entries.find((entry) => entry.kind === "message" && entry.id === id)
      return message?.kind === "message" ? { text: message.rawText ?? message.blocks.filter((block) => block.type === "text").map((block) => block.type === "text" ? block.text : "").join("\n") } : undefined
    } })
    if (firstTurnId) ids.add(firstTurnId)
  }
  return ids
}

export function hasResumableConversationContext(
  entries: ReturnType<typeof reducerInit>["entries"]
): boolean {
  return hasResumableUiConversationContext(entries)
}
