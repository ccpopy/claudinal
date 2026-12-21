import type { ClaudeEvent } from "@/types/events"
import { abandonedBlockIndex, eventInputIds } from "./submission"
import { isForwardedSubagentEvent } from "./subagents"

export interface StreamSample {
  /** Monotonic per process; lets the trend chart animate a sample as it shifts. */
  seq: number
  model?: string
  ttftMs?: number
  outputTokens?: number
  cachePercent?: number
  rate?: number
  spanMs: number
  cliTiming?: { prepareMs: number; waitForStreamMs: number }
}

type Usage = {
  input_tokens?: number
  output_tokens?: number
  cache_creation_input_tokens?: number
  cache_read_input_tokens?: number
}

interface StreamFrame {
  type: string
  index?: number
  message?: { id?: string; role: string; model?: string; usage?: Usage }
  content_block?: { type?: string; text?: string; thinking?: string }
  delta?: { text?: string; thinking?: string; partial_json?: string }
  usage?: Usage
}

interface InFlight {
  inputIds: string[]
  model?: string
  messageId?: string
  sentAt?: number
  firstBlock?: number
  /** Start of a reasoning block. Its content arrives in one burst when it ends. */
  reasoningStart?: number
  first?: number
  last?: number
  ttftMs?: number
  usage: Usage
}

// Shared by every process, so samples from different sessions never share a seq.
let nextSeq = 0

/** One live CLI process. Keep only timings and counts, never prompts or chunks. */
export class StreamMetrics {
  private pending = new Map<string, number>()
  private current?: InFlight
  private turn?: { inputIds: string[]; ttftMs: number; sample?: StreamSample }
  samples: readonly StreamSample[] = []

  sent(id: string, guide: boolean, now = performance.now()) {
    if (!guide) {
      this.pending.clear()
      this.turn = undefined
    }
    this.pending.set(id, now)
  }

  discard(id: string) {
    this.pending.delete(id)
  }

  observe(event: ClaudeEvent, now = performance.now()) {
    if (event.type !== "stream_event" && event.type !== "result") return
    if (isForwardedSubagentEvent(event) || event.isReplay || event.isSynthetic) return
    if (event.type === "result") {
      const ids = eventInputIds(event)
      const prepare = event.time_to_request_ms
      const open = event.ttft_stream_ms
      // CLI timings share a turn origin. They exclude parts of the user's
      // wait, and result.ttft_ms measures a complete message, not first text.
      if (event.subtype === "success" && event.is_error === false && event.terminal_reason === "completed"
        && this.turn?.sample && this.turn.inputIds.some((id) => ids?.includes(id))
        && typeof prepare === "number" && Number.isFinite(prepare) && prepare >= 0
        && typeof open === "number" && Number.isFinite(open) && open >= prepare) {
        const latest = this.turn.sample
        this.samples = [...this.samples.slice(0, -1), { ...latest, cliTiming: { prepareMs: prepare, waitForStreamMs: open - prepare } }]
      }
      this.current = undefined
      this.turn = undefined
      if (ids) ids.forEach((id) => this.discard(id))
      else this.pending.clear()
      return
    }

    const frame = event.event as StreamFrame | undefined
    if (!frame) return
    if (frame.type === "message_start") {
      this.current = undefined
      const message = frame.message
      if (message?.role !== "assistant") return
      const inputIds = eventInputIds(event) ?? (!this.turn && this.pending.size === 1 ? [...this.pending.keys()] : [])
      const sentAt = inputIds.map((id) => this.pending.get(id)).find((time) => time !== undefined)
      this.current = { inputIds, messageId: message.id, model: message.model, sentAt, usage: { ...message.usage, output_tokens: undefined } }
      return
    }

    const current = this.current
    if (!current) return
    if (frame.type === "message_delta") {
      Object.assign(current.usage, frame.usage)
    } else if (frame.type === "content_block_start" || frame.type === "content_block_delta") {
      const part = frame.type === "content_block_start" ? frame.content_block : frame.delta
      const at = typeof event.claudinalStreamMs === "number" ? event.claudinalStreamMs : now
      // Reasoning is generated between its block start and its single closing
      // burst; timing from visible content would count its tokens in no time.
      const blockType = frame.type === "content_block_start" ? frame.content_block?.type : undefined
      if ((blockType === "thinking" || blockType === "redacted_thinking") && current.first === undefined) {
        current.reasoningStart ??= at
      }
      if (!part?.text && !part?.thinking && !frame.delta?.partial_json) return
      if (current.first === undefined) {
        current.first = at
        current.firstBlock = frame.index
        if (current.sentAt !== undefined) current.ttftMs = now - current.sentAt
      }
      current.last = at
    } else if (frame.type === "message_stop") {
      this.current = undefined
      if (current.first === undefined || current.last === undefined) return
      const cut = abandonedBlockIndex(event.abandoned_blocks, current.messageId)
      // A full retry can omit the input ID. A continuation keeps the TTFT
      // of the committed prefix, but the partial usage cannot give a rate.
      if (event.abandoned_blocks && (cut === undefined || current.firstBlock === undefined || current.firstBlock >= cut)) return
      current.inputIds.forEach((id) => this.discard(id))
      if (current.ttftMs !== undefined) this.turn = { inputIds: current.inputIds, ttftMs: current.ttftMs }
      if (cut !== undefined) return
      const { input_tokens: input, cache_read_input_tokens: read, cache_creation_input_tokens: created = 0,
        output_tokens: output } = current.usage
      const spanMs = current.last - Math.min(current.reasoningStart ?? current.first, current.first)
      const outputTokens = typeof output === "number" && Number.isSafeInteger(output) && output > 0 ? output : undefined
      // A single burst cannot give a meaningful rate. Usage is cumulative
      // within one model response, including thoughts and tool arguments.
      const rate = outputTokens && outputTokens > 1 && spanMs >= 16 ? (outputTokens - 1) * 1000 / spanMs : undefined
      if (current.ttftMs === undefined && outputTokens === undefined) return
      const total = typeof input === "number" && input >= 0 && typeof read === "number" && read >= 0
        && typeof created === "number" && created >= 0 ? input + created + read : 0
      const cachePercent = total > 0 && typeof read === "number" ? read / total * 100 : undefined
      const sample = { seq: nextSeq++, model: current.model, outputTokens, ttftMs: this.turn?.ttftMs, rate, spanMs, cachePercent }
      if (this.turn) this.turn.sample = sample
      this.samples = [...this.samples.slice(-13), sample]
    }
  }
}

export function averageRate(samples: readonly StreamSample[]): number | undefined {
  let weighted = 0, ms = 0
  for (const sample of samples) {
    if (sample.rate === undefined) continue
    weighted += sample.rate * sample.spanMs
    ms += sample.spanMs
  }
  return ms ? weighted / ms : undefined
}
