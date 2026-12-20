import { useEffect, useMemo, useRef, useState } from "react"
import { ShieldAlert, ShieldCheck, XCircle } from "lucide-react"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { buildPermissionAllowResponse } from "@/lib/permissionPolicy"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle
} from "@/components/ui/dialog"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  resolvePermissionRequest,
  type PermissionRequestPayload,
  type PermissionUpdate
} from "@/lib/ipc"
import {
  canRememberExactPermission,
  canRememberCategoryPermission,
  classifyPermissionRequestCategory,
  rememberCategoryPermissionRequest,
  rememberExactPermissionRequest
} from "@/lib/permissionMemory"

interface Props {
  request: PermissionRequestPayload | null
  onSettled: (requestId: string) => void
  canSettle?: () => boolean
}

export function PermissionDialog({ request, onSettled, canSettle }: Props) {
  const [busy, setBusy] = useState(false)
  const [bashGrant, setBashGrant] = useState<PermissionRequestPayload | null>(null)
  const replyingRef = useRef(false)
  const activeRequestRef = useRef(request)
  activeRequestRef.current = request
  const contentRef = useRef<HTMLDivElement | null>(null)
  const addRulesSuggestion = useMemo(
    () => firstAddRulesSuggestion(request),
    [request]
  )
  const acceptEditsSuggestion = useMemo(
    () => firstAcceptEditsSuggestion(request),
    [request]
  )
  const canRememberExact = canRememberExactPermission(request)
  const canRememberCategory = canRememberCategoryPermission(request)
  const permissionCategory = useMemo(
    () => classifyPermissionRequestCategory(request),
    [request]
  )
  const isEdit = isEditRequest(request)
  const supportsPermissionUpdates = request?.transport !== "mcp"

  useEffect(() => {
    setBusy(false)
    replyingRef.current = false
  }, [request?.session_id, request?.request_id])

  const settle = async (response: Record<string, unknown>, remember?: "exact" | "category") => {
    if (!request || busy || replyingRef.current || canSettle?.() === false) return
    replyingRef.current = true
    setBusy(true)
    try {
      await resolvePermissionRequest({
        sessionId: request.session_id,
        requestId: request.request_id,
        transport: request.transport ?? null,
        response
      })
    } catch (e) {
      toast.error(`权限响应失败: ${String(e)}`)
      if (activeRequestRef.current?.session_id === request.session_id && activeRequestRef.current?.request_id === request.request_id) {
        replyingRef.current = false
        setBusy(false)
      }
      return
    }
    if (remember && canSettle?.() !== false) {
      try {
        const rule = remember === "exact" ? rememberExactPermissionRequest(request) : rememberCategoryPermissionRequest(request)
        toast.success(`已记住项目规则 · ${rule.label}`)
      } catch (error) {
        toast.error(`本次已允许，保存规则失败：${String(error)}`)
      }
    }
    onSettled(request.request_id)
  }

  const deny = () =>
    settle({
      behavior: "deny",
      decisionClassification: "user_reject",
      message: "用户拒绝了这次权限请求，请不要执行该操作。"
    })

  const allowRule = (rule: PermissionUpdate, destination: "session" | "localSettings") => {
    if (!request) return
    const source = destination === "session" ? "user_temporary" : "user_permanent"
    void settle(buildPermissionAllowResponse(request, source, [{ ...rule, destination }]))
  }
  const hasOptions = canRememberExact || canRememberCategory || (supportsPermissionUpdates && (isEdit || addRulesSuggestion))
  const tool = request?.request.tool_name ?? request?.request.display_name ?? "未知工具"
  const bash = supportsPermissionUpdates && request?.request.tool_name === "Bash"
  const allowSessionBash = bash && bashGrant === request
  const description = request?.request.description
  const input = request?.request.input
  return (
    <Dialog
      open={!!request}
      onOpenChange={(open) => {
        if (!open && request && !busy) deny()
      }}
    >
      <DialogContent
        ref={contentRef}
        tabIndex={-1}
        className="grid max-h-[85vh] max-w-2xl grid-rows-[auto_minmax(0,1fr)_auto] overflow-hidden"
        onOpenAutoFocus={(event) => {
          event.preventDefault()
          contentRef.current?.focus({ preventScroll: true })
        }}
        onEscapeKeyDown={(event) => event.preventDefault()}
        onInteractOutside={(event) => event.preventDefault()}
        onPointerDownOutside={(event) => event.preventDefault()}
      >
        <DialogHeader className="pr-6">
          <DialogTitle className="flex items-center gap-2 break-all">
            <ShieldAlert className="size-5 shrink-0 text-warn" />
            需要授权 · {tool}
          </DialogTitle>
          <DialogDescription className="break-all" title={request?.session_id}>
            {request?.cwd ?? request?.session_id}
          </DialogDescription>
        </DialogHeader>
        {request && <ScrollArea className="min-h-0 overflow-hidden">
          <div className="space-y-3 pr-3 text-sm">
            {description && description !== tool && description !== input?.command && description !== input?.file_path &&
              <p className="break-words">{description}</p>}
            <ToolInputView input={input} />
            {bash && <div className="space-y-1">
              <label className="flex w-fit cursor-pointer items-center gap-2">
                <Checkbox checked={allowSessionBash} disabled={busy}
                  onCheckedChange={(checked) => setBashGrant(checked === true ? request : null)} />
                本会话允许所有 Bash 命令
              </label>
              {allowSessionBash && <p className="pl-6 text-xs text-warn" role="status">包括写入和删除文件。会话进程重启后失效。</p>}
            </div>}
            {!allowSessionBash && hasOptions && <details key={request.request_id} className="border-t pt-3">
              <summary className="cursor-pointer text-sm font-medium">更多授权范围</summary>
              <div className="mt-3 space-y-3">
                {supportsPermissionUpdates && isEdit && <Button variant="outline" size="sm" disabled={busy}
                  onClick={() => allowRule(acceptEditsSuggestion ?? { type: "setMode", mode: "acceptEdits" }, "session")}>
                  本会话允许所有编辑
                </Button>}
                {supportsPermissionUpdates && addRulesSuggestion && <div className="space-y-2">
                  {addRulesSuggestion.rules?.map((rule, i) => <div key={i} className="break-all font-mono text-xs">
                    {rule.toolName ?? tool}{rule.ruleContent && ` (${rule.ruleContent})`}
                  </div>)}
                  <div className="flex flex-wrap gap-2">
                    <Button variant="outline" size="sm" disabled={busy} onClick={() => allowRule(addRulesSuggestion, "session")}>本会话允许此规则</Button>
                    <Button variant="outline" size="sm" disabled={busy} onClick={() => allowRule(addRulesSuggestion, "localSettings")}>本项目始终允许此规则</Button>
                  </div>
                </div>}
                {canRememberExact && <Button variant="outline" size="sm" disabled={busy}
                  onClick={() => settle(buildPermissionAllowResponse(request, "user_permanent"), "exact")}>
                  本项目始终允许此命令
                </Button>}
                {canRememberCategory && permissionCategory && <div className="space-y-2 text-xs">
                  <p>{permissionCategory.scope}</p>
                  <p className="text-muted-foreground">{permissionCategory.risk}</p>
                  <Button variant="outline" size="sm" disabled={busy}
                    onClick={() => settle(buildPermissionAllowResponse(request, "user_permanent"), "category")}>
                    本项目允许 · {permissionCategory.label}
                  </Button>
                </div>}
              </div>
            </details>}
          </div>
        </ScrollArea>}
        <DialogFooter>
          <Button type="button" variant="outline" onClick={deny} disabled={!request || busy}>
            <XCircle />拒绝
          </Button>
          <Button type="button" onClick={() => allowSessionBash
            ? allowRule({ type: "addRules", behavior: "allow", rules: [{ toolName: "Bash" }] }, "session")
            : request && settle(buildPermissionAllowResponse(request))} disabled={!request || busy}>
            <ShieldCheck />{allowSessionBash ? "允许本会话" : "允许一次"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function firstAddRulesSuggestion(
  request: PermissionRequestPayload | null
): PermissionUpdate | null {
  const suggestions = request?.request.permission_suggestions
  if (!Array.isArray(suggestions)) return null
  return (
    suggestions.find(
      (s) =>
        s &&
        typeof s === "object" &&
        s.type === "addRules" &&
        s.behavior === "allow" &&
        Array.isArray(s.rules) &&
        s.rules.length > 0
    ) ?? null
  )
}

function firstAcceptEditsSuggestion(
  request: PermissionRequestPayload | null
): PermissionUpdate | null {
  const suggestions = request?.request.permission_suggestions
  if (!Array.isArray(suggestions)) return null
  return (
    suggestions.find(
      (s) =>
        s &&
        typeof s === "object" &&
        s.type === "setMode" &&
        s.mode === "acceptEdits"
    ) ?? null
  )
}

function isEditRequest(request: PermissionRequestPayload | null): boolean {
  const name = request?.request.tool_name?.toLowerCase()
  return (
    name === "write" ||
    name === "edit" ||
    name === "multiedit" ||
    name === "notebookedit"
  )
}

function ToolInputView({
  input
}: {
  input: Record<string, unknown> | undefined
}) {
  const entries = input ? Object.entries(input) : []
  if (entries.length === 1 && entries[0][0] === "command" && typeof entries[0][1] === "string") {
    return <pre className="whitespace-pre-wrap break-all rounded-md border bg-muted/30 p-3 font-mono text-sm">{entries[0][1]}</pre>
  }
  if (entries.length === 0) {
    return (
      <div className="rounded-md border bg-muted/30 px-3 py-2 text-xs text-muted-foreground">
        无参数
      </div>
    )
  }
  return (
    <div className="space-y-2 rounded-md border bg-muted/30 p-3 text-xs">
      {entries.map(([key, value]) => (
        <ToolInputField key={key} name={key} value={value} />
      ))}
    </div>
  )
}

function ToolInputField({ name, value }: { name: string; value: unknown }) {
  if (value == null || typeof value === "boolean" || typeof value === "number") {
    return (
      <div className="flex flex-wrap items-baseline gap-2">
        <span className="font-mono text-muted-foreground">{name}:</span>
        <span className="font-mono">{String(value)}</span>
      </div>
    )
  }
  if (typeof value === "string") {
    const isLong = value.includes("\n") || value.length > 80
    if (isLong) {
      return (
        <div className="space-y-1">
          <div className="font-mono text-muted-foreground">{name}</div>
          <pre className="rounded border bg-background p-2 font-mono whitespace-pre-wrap break-all">
            {value}
          </pre>
        </div>
      )
    }
    return (
      <div className="flex flex-wrap items-baseline gap-2">
        <span className="font-mono text-muted-foreground">{name}:</span>
        <span className="font-mono break-all">{value}</span>
      </div>
    )
  }
  return (
    <div className="space-y-1">
      <div className="font-mono text-muted-foreground">{name}</div>
      <pre className="rounded border bg-background p-2 font-mono whitespace-pre-wrap break-all">
        {JSON.stringify(value, null, 2)}
      </pre>
    </div>
  )
}
