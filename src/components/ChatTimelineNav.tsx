import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent
} from "react"
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger
} from "@/components/ui/tooltip"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  chatTimelineMarkerWidth,
  chatTimelineRailLeft
} from "@/lib/chatTimeline"
import { cn } from "@/lib/utils"

const MARKER_HEIGHT = 2
const MARKER_GAP = 8
const MARKER_PITCH = MARKER_HEIGHT + MARKER_GAP

export interface ChatTimelineItem {
  id: string
  role: "user" | "assistant"
  label: string
  preview: string
  time: string
  queued?: boolean
}

interface Props {
  items: ChatTimelineItem[]
  activeId: string | null
  visibleIds: ReadonlySet<string>
  onSelect: (id: string) => void
}

export function ChatTimelineNav({
  items,
  activeId,
  visibleIds,
  onSelect
}: Props) {
  const hasItems = items.length > 0
  const boundaryRef = useRef<HTMLElement | null>(null)
  const contentRef = useRef<HTMLDivElement | null>(null)
  const pointerFrameRef = useRef<number | null>(null)
  const [railHeight, setRailHeight] = useState<number | null>(null)
  const [railLeft, setRailLeft] = useState<number | null>(null)
  const [preview, setPreview] = useState<{ id: string; y: number | null } | null>(null)

  useEffect(() => {
    const boundary = boundaryRef.current
    const container = boundary?.closest<HTMLElement>("[data-slot='scroll-area']")
    const messageColumn = container?.querySelector<HTMLElement>(
      "[data-message-stream-content]"
    )
    if (!container || !messageColumn) return

    const measure = () => {
      const containerRect = container.getBoundingClientRect()
      const messageColumnRect = messageColumn.getBoundingClientRect()
      const next = chatTimelineRailLeft(messageColumnRect.left - containerRect.left)
      setRailLeft((current) => (current === next ? current : next))
    }

    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(container)
    observer.observe(messageColumn)
    return () => {
      observer.disconnect()
    }
  }, [hasItems])

  useEffect(() => {
    const boundary = boundaryRef.current
    const content = contentRef.current
    if (!boundary || !content) return

    const measure = () => {
      const available = boundary.clientHeight
      const contentHeight = content.scrollHeight
      if (available <= 0 || contentHeight <= 0) return
      const next = Math.ceil(Math.min(contentHeight, available))
      setRailHeight((current) => (current === next ? current : next))
    }

    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(boundary)
    observer.observe(content)
    return () => observer.disconnect()
  }, [items, railLeft])

  const dismiss = useCallback(() => {
    if (pointerFrameRef.current !== null) {
      window.cancelAnimationFrame(pointerFrameRef.current)
      pointerFrameRef.current = null
    }
    setPreview(null)
  }, [])

  const handlePointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (event.pointerType === "touch") return
    const marker = (event.target as HTMLElement).closest<HTMLButtonElement>("[data-marker-id]")
    const id = marker?.dataset.markerId
    if (!id) return dismiss()
    const y = event.clientY
    if (pointerFrameRef.current !== null) window.cancelAnimationFrame(pointerFrameRef.current)
    pointerFrameRef.current = window.requestAnimationFrame(() => {
      pointerFrameRef.current = null
      const content = contentRef.current
      if (content && marker.matches(":hover")) setPreview({ id, y: y - content.getBoundingClientRect().top })
    })
  }

  // A portalled tooltip can outlive its trigger's hover after blur, scroll or reflow.
  const previewOpen = preview !== null
  useEffect(() => {
    const leave = (event: PointerEvent) => {
      if (!contentRef.current?.contains(event.target as Node)) dismiss()
    }
    window.addEventListener("blur", dismiss)
    document.addEventListener("visibilitychange", dismiss)
    if (previewOpen) document.addEventListener("pointermove", leave, true)
    return () => {
      window.removeEventListener("blur", dismiss)
      document.removeEventListener("visibilitychange", dismiss)
      document.removeEventListener("pointermove", leave, true)
    }
  }, [previewOpen, dismiss])

  useEffect(() => {
    if (!preview) return
    const marker = contentRef.current?.querySelector<HTMLButtonElement>('[data-preview]')
    if (!marker?.matches(preview.y === null ? ":focus-visible" : ":hover") || !marker.getClientRects().length) dismiss()
  }, [items, railLeft, railHeight, preview, dismiss])

  useEffect(() => () => {
    if (pointerFrameRef.current !== null) window.cancelAnimationFrame(pointerFrameRef.current)
  }, [])

  if (!hasItems) return null
  return (
    <nav
      ref={boundaryRef}
      aria-label="对话时间线导航"
      // 宽屏固定贴近主面板左缘；空间变窄时跟随消息列左缘，放不下完整 rail 就隐藏。
      className="pointer-events-none absolute bottom-6 top-6 z-20 hidden w-10 items-center lg:flex"
      style={{
        display: railLeft === null ? "none" : undefined,
        left: railLeft ?? undefined
      }}
    >
      <div
        className="pointer-events-auto relative w-full"
        style={railHeight ? { height: railHeight } : undefined}
      >
        <ScrollArea className="h-full w-full" onScrollCapture={dismiss}>
          <div
            ref={contentRef}
            className="flex cursor-pointer flex-col gap-2 pr-2.5"
            onPointerMove={handlePointerMove}
            onPointerLeave={dismiss}
            onPointerCancel={dismiss}
          >
            {items.map((item, index) => {
              const active = item.id === activeId
              const visible = visibleIds.has(item.id)
              const shown = preview?.id === item.id
              const focused = shown && preview.y === null
              const markerCenterY = index * MARKER_PITCH + MARKER_HEIGHT / 2
              const markerWidth = chatTimelineMarkerWidth(
                focused ? markerCenterY : preview?.y ?? null,
                markerCenterY
              )
              return (
                <Tooltip
                  key={item.id}
                  open={shown}
                  delayDuration={0}
                  disableHoverableContent
                >
                  <TooltipTrigger asChild>
                    <button
                      type="button"
                      aria-label={`跳转到${item.label}`}
                      aria-current={active ? "location" : undefined}
                      data-marker-id={item.id}
                      data-preview={shown ? "" : undefined}
                      onClick={() => { dismiss(); onSelect(item.id) }}
                      onFocus={(event) => {
                        if (event.currentTarget.matches(":focus-visible")) setPreview({ id: item.id, y: null })
                      }}
                      onBlur={() => { if (focused) dismiss() }}
                      className={cn(
                        "group/timeline-marker relative flex h-0.5 w-full shrink-0 items-center justify-start rounded-full outline-none focus-visible:ring-2 focus-visible:ring-ring/60 focus-visible:ring-offset-2 focus-visible:ring-offset-background",
                        item.queued && "opacity-60"
                      )}
                    >
                      <span aria-hidden className="absolute -inset-y-1 inset-x-0" />
                      <span
                        className={cn(
                          "h-full rounded-full transition-[width,background-color,opacity] duration-100 ease-out motion-reduce:transition-none",
                          visible || active
                            ? "bg-foreground/70"
                            : "bg-muted-foreground/30",
                          shown && "bg-foreground/90"
                        )}
                        style={{ width: markerWidth }}
                      />
                    </button>
                  </TooltipTrigger>
                  <TooltipContent
                    onEscapeKeyDown={dismiss}
                    onPointerDownOutside={dismiss}
                    side="right"
                    align="center"
                    sideOffset={10}
                    className="pointer-events-none w-72 rounded-xl p-3 shadow-lg data-[state=closed]:hidden [animation-duration:0ms] sm:w-80"
                  >
                    <div className="space-y-1.5">
                      <div className="flex items-center justify-between gap-2 text-[12px] text-muted-foreground">
                        <span>{item.label}</span>
                        {item.time && (
                          <span className="font-mono">{item.time}</span>
                        )}
                      </div>
                      <div className="min-w-0 overflow-hidden">
                        <div className="line-clamp-4 min-w-0 whitespace-normal break-words text-sm leading-relaxed text-card-foreground [overflow-wrap:anywhere]">
                          {item.preview}
                        </div>
                      </div>
                    </div>
                  </TooltipContent>
                </Tooltip>
              )
            })}
          </div>
        </ScrollArea>
      </div>
    </nav>
  )
}
