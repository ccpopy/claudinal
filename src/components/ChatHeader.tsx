import {
  Archive,
  ArchiveRestore,
  Bot,
  Copy,
  FileText,
  FolderOpen,
  GitCompareArrows,
  MoreHorizontal,
  Pencil,
  Pin,
  PinOff,
  Trash2,
  Waypoints
} from "lucide-react"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger
} from "@/components/ui/dropdown-menu"
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger
} from "@/components/ui/tooltip"
import { openPath } from "@/lib/ipc"
import { isPinned, togglePin } from "@/lib/pinned"
import type { Project } from "@/lib/projects"

interface Props {
  project: Project
  resumeSessionId: string | null
  jsonlSessionId: string | null
  title: string
  archived?: boolean
  onPinChange?: () => void
  onRename?: () => void
  onArchive?: () => void
  onDelete?: () => void
  onShowDiff?: () => void
  diffCount?: number
  onShowCollabFlow?: () => void
  collabEnabled?: boolean
  collabActiveCount?: number
  collabAttentionCount?: number
  onShowSubagents?: () => void
  subagentCount?: number
  runningSubagentCount?: number
}

export function ChatHeader({
  project,
  resumeSessionId,
  jsonlSessionId,
  title,
  archived = false,
  onPinChange,
  onRename,
  onArchive,
  onDelete,
  onShowDiff,
  diffCount = 0,
  onShowCollabFlow,
  collabEnabled = false,
  collabActiveCount = 0,
  collabAttentionCount = 0,
  onShowSubagents,
  subagentCount = 0,
  runningSubagentCount = 0
}: Props) {
  const pinTarget = resumeSessionId ?? jsonlSessionId
  const pinned = pinTarget ? isPinned(project.id, pinTarget) : false

  const copy = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text)
      toast.success(`${label}已复制`)
    } catch (e) {
      toast.error(`复制失败: ${String(e)}`)
    }
  }

  const handleOpen = () =>
    openPath(project.cwd).catch((e) => toast.error(`打开失败: ${String(e)}`))

  const handleTogglePin = () => {
    if (!pinTarget) {
      toast.error("当前没有会话，发起对话后可置顶")
      return
    }
    togglePin(project.id, pinTarget)
    onPinChange?.()
  }

  const resumeCmd = pinTarget
    ? `claude --resume ${pinTarget}`
    : null

  return (
    <header className="px-3 py-2 shrink-0">
      <div className="flex items-center gap-2 min-w-0">
        <span
          className="text-sm font-medium truncate min-w-0 max-w-[28ch]"
          title={title}
        >
          {title}
        </span>
        {archived && (
          <span
            title="此会话已归档；可在侧边栏「设置 - 已归档对话」中恢复"
            className="shrink-0 rounded border border-primary/30 bg-primary/15 px-1.5 py-0.5 text-[12px] font-medium text-primary"
          >
            已归档
          </span>
        )}
        <span className="text-xs text-muted-foreground/70 shrink-0">·</span>
        <span
          className="text-xs text-muted-foreground truncate min-w-0 max-w-[16ch] font-mono"
          title={project.cwd}
        >
          {project.name}
        </span>
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              variant="ghost"
              size="icon"
              className="size-7 shrink-0 text-muted-foreground hover:text-foreground"
              aria-label="更多操作"
              title="更多"
            >
              <MoreHorizontal className="size-4" />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="start" className="min-w-[200px]">
            <DropdownMenuItem onSelect={handleTogglePin}>
              {pinned ? <PinOff /> : <Pin />}
              <span>{pinned ? "取消置顶" : "置顶会话"}</span>
            </DropdownMenuItem>
            <DropdownMenuItem
              onSelect={() => onRename?.()}
              disabled={!onRename}
            >
              <Pencil />
              <span>重命名会话</span>
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem onSelect={handleOpen}>
              <FolderOpen />
              <span>打开项目目录</span>
            </DropdownMenuItem>
            <DropdownMenuItem
              onSelect={() =>
                pinTarget
                  ? copy(pinTarget, "会话 ID")
                  : toast.error("当前没有 session id")
              }
            >
              <Copy />
              <span>复制会话 ID</span>
            </DropdownMenuItem>
            <DropdownMenuItem
              onSelect={() =>
                resumeCmd
                  ? copy(resumeCmd, "继续会话命令")
                  : toast.error("当前没有 session id")
              }
            >
              <FileText />
              <span>复制 resume 命令</span>
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem
              onSelect={() => onArchive?.()}
              disabled={!onArchive}
            >
              {archived ? <ArchiveRestore /> : <Archive />}
              <span>{archived ? "取消归档" : "归档会话"}</span>
            </DropdownMenuItem>
            <DropdownMenuItem
              onSelect={() => onDelete?.()}
              disabled={!onDelete}
              className="text-destructive data-[highlighted]:bg-destructive/10 data-[highlighted]:text-destructive"
            >
              <Trash2 />
              <span>删除会话</span>
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>

        <div className="ml-auto flex items-center gap-1">
          {onShowSubagents && (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  variant="ghost"
                  size="icon"
                  className="size-7 text-muted-foreground hover:text-foreground relative"
                  aria-label="子智能体"
                  onClick={() => onShowSubagents()}
                  disabled={subagentCount === 0}
                >
                  <Waypoints className="size-4" />
                  {subagentCount > 0 && (
                    <span className="absolute -right-1 -top-1 inline-flex size-4 items-center justify-center rounded-full bg-primary text-[12px] font-medium text-primary-foreground">
                      {subagentCount > 9 ? "9+" : subagentCount}
                    </span>
                  )}
                  {runningSubagentCount > 0 && (
                    <span className="absolute bottom-0 right-0 size-1.5 rounded-full bg-connected ring-1 ring-background animate-pulse" />
                  )}
                </Button>
              </TooltipTrigger>
              <TooltipContent side="bottom">
                {subagentCount === 0
                  ? "暂无子智能体"
                  : runningSubagentCount > 0
                    ? `子智能体（${runningSubagentCount} 个运行中）`
                    : `子智能体（${subagentCount}）`}
              </TooltipContent>
            </Tooltip>
          )}
          {onShowCollabFlow && (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  variant="ghost"
                  size="icon"
                  className="size-7 text-muted-foreground hover:text-foreground relative"
                  aria-label="蜂群协同"
                  onClick={() => onShowCollabFlow()}
                >
                  <Bot className="size-4" />
                  {collabAttentionCount > 0 ? (
                    <span className="absolute -right-1 -top-1 inline-flex size-4 items-center justify-center rounded-full bg-warn text-[12px] font-medium text-background ring-1 ring-warn/50">
                      {collabAttentionCount > 9 ? "9+" : collabAttentionCount}
                    </span>
                  ) : collabActiveCount > 0 ? (
                    <>
                      <span className="absolute -right-1 -top-1 inline-flex size-4 items-center justify-center rounded-full bg-primary text-[12px] font-medium text-primary-foreground">
                        {collabActiveCount > 9 ? "9+" : collabActiveCount}
                      </span>
                      <span className="absolute bottom-0 right-0 size-1.5 rounded-full bg-connected ring-1 ring-background animate-pulse" />
                    </>
                  ) : (
                    collabEnabled && (
                      <span className="absolute top-0.5 right-0.5 size-1.5 rounded-full bg-primary" />
                    )
                  )}
                </Button>
              </TooltipTrigger>
              <TooltipContent side="bottom">
                {collabAttentionCount > 0
                  ? `蜂群协同（${collabAttentionCount} 项待处理）`
                  : collabActiveCount > 0
                    ? `蜂群协同（${collabActiveCount} 个 Agent 运行中）`
                    : collabEnabled
                      ? "蜂群协同（已启用）"
                      : "蜂群协同（未启用）"}
              </TooltipContent>
            </Tooltip>
          )}
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                variant="ghost"
                size="icon"
                className="size-7 text-muted-foreground hover:text-foreground relative"
                aria-label="文件 diff"
                onClick={() => onShowDiff?.()}
                disabled={!onShowDiff || diffCount === 0}
              >
                <GitCompareArrows className="size-4" />
                {diffCount > 0 && (
                  <span className="absolute -top-1 -right-1 size-4 rounded-full bg-primary text-primary-foreground text-[12px] font-medium inline-flex items-center justify-center">
                    {diffCount > 9 ? "9+" : diffCount}
                  </span>
                )}
              </Button>
            </TooltipTrigger>
            <TooltipContent side="bottom">
              {diffCount > 0 ? `文件 diff（${diffCount}）` : "暂无文件变更"}
            </TooltipContent>
          </Tooltip>
        </div>
      </div>
    </header>
  )
}
