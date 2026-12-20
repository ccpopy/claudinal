import { useEffect, useRef, useState, useCallback } from "react"
import type { UnlistenFn } from "@tauri-apps/api/event"
import { toast } from "sonner"
import {
  claudeWorkspaceTrustInfo, trustClaudeWorkspace, listenPermissionRequests,
  resolvePermissionRequest
} from "@/lib/ipc"
import { findPermissionMemoryMatch } from "@/lib/permissionMemory"
import { autoApprovePermissionRequest, buildPermissionAllowResponse } from "@/lib/permissionPolicy"
import { shouldPromptClaudeWorkspaceTrust, type ClaudeWorkspaceTrustInfo } from "@/lib/claudeWorkspaceTrust"
import type { SessionState } from "@/session/useSessionState"

type PendingClaudeWorkspaceTrust = {
  cwd: string
  info: ClaudeWorkspaceTrustInfo
}

export type SessionAccess = ReturnType<typeof useSessionAccess>

export function useSessionAccess(session: SessionState) {
  const {
    project, setSidebarRefreshKey, setRunningTick, setPermissionRequests, sessionIdRef,
    activeRuntimeIdRef, runningSessionsRef, switchTokenRef, permissionReceiptsRef
  } = session

  const [inputConfirmation, setInputConfirmation] = useState<{ title: string; description: string; confirmText: string } | null>(null)
  const inputDecisionRef = useRef<((accepted: boolean) => void) | null>(null)
  const confirmInputAction = useCallback((title: string, description: string, confirmText: string) => new Promise<boolean>((resolve) => {
    inputDecisionRef.current?.(false)
    inputDecisionRef.current = resolve
    setInputConfirmation({ title, description, confirmText })
  }), [])
  const settleInputAction = useCallback((accepted: boolean) => {
    const resolve = inputDecisionRef.current
    inputDecisionRef.current = null
    setInputConfirmation(null)
    resolve?.(accepted)
  }, [])
  useEffect(() => () => { inputDecisionRef.current?.(false) }, [])

  const [pendingClaudeWorkspaceTrust, setPendingClaudeWorkspaceTrust] =
    useState<PendingClaudeWorkspaceTrust | null>(null)
  const claudeWorkspaceTrustDecisionRef = useRef<
    ((trusted: boolean) => void) | null
  >(null)
  const claudeWorkspaceTrustCheckRef = useRef<Promise<boolean> | null>(null)

  const settleClaudeWorkspaceTrust = useCallback((trusted: boolean) => {
    const resolve = claudeWorkspaceTrustDecisionRef.current
    claudeWorkspaceTrustDecisionRef.current = null
    setPendingClaudeWorkspaceTrust(null)
    resolve?.(trusted)
  }, [])

  const ensureClaudeWorkspaceTrust = useCallback(async (): Promise<boolean> => {
    if (!project) return true
    if (activeRuntimeIdRef.current ?? sessionIdRef.current) return true
    if (claudeWorkspaceTrustCheckRef.current) {
      return claudeWorkspaceTrustCheckRef.current
    }

    const cwd = project.cwd
    const switchToken = switchTokenRef.current
    const check = (async () => {
      let info: ClaudeWorkspaceTrustInfo
      try {
        info = await claudeWorkspaceTrustInfo(cwd)
      } catch (error) {
        toast.error(`检查 Claude 工作区信任失败：${String(error)}`)
        return false
      }
      if (switchToken !== switchTokenRef.current) return false
      if (!shouldPromptClaudeWorkspaceTrust(info)) return true

      return new Promise<boolean>((resolve) => {
        claudeWorkspaceTrustDecisionRef.current = resolve
        setPendingClaudeWorkspaceTrust({ cwd, info })
      })
    })()
    claudeWorkspaceTrustCheckRef.current = check
    try {
      return await check
    } finally {
      if (claudeWorkspaceTrustCheckRef.current === check) {
        claudeWorkspaceTrustCheckRef.current = null
      }
    }
  }, [project])

  const trustPendingClaudeWorkspace = useCallback(async () => {
    if (!pendingClaudeWorkspaceTrust) {
      throw new Error("没有待确认的 Claude 工作区")
    }
    const info = await trustClaudeWorkspace(pendingClaudeWorkspaceTrust.cwd)
    if (!info.trusted) {
      throw new Error("Claude 工作区信任状态未写入")
    }
    settleClaudeWorkspaceTrust(true)
  }, [pendingClaudeWorkspaceTrust, settleClaudeWorkspaceTrust])

  useEffect(() => {
    if (
      pendingClaudeWorkspaceTrust &&
      pendingClaudeWorkspaceTrust.cwd !== project?.cwd
    ) {
      settleClaudeWorkspaceTrust(false)
    }
  }, [pendingClaudeWorkspaceTrust, project?.cwd, settleClaudeWorkspaceTrust])

  useEffect(
    () => () => {
      const resolve = claudeWorkspaceTrustDecisionRef.current
      claudeWorkspaceTrustDecisionRef.current = null
      resolve?.(false)
    },
    []
  )

  const settlePermissionRequest = useCallback(
    (runtimeId: string, requestId: string) => {
      permissionReceiptsRef.current.settle(runtimeId, requestId)
      const run = runningSessionsRef.current.get(runtimeId)
      const changed = !!run?.pendingPermissionRequestIds.delete(requestId)
      if (run && !run.pendingPermissionRequestIds.size) run.permissionSince = null
      setPermissionRequests((cur) =>
        cur.filter((request) => request.session_id !== runtimeId || request.request_id !== requestId)
      )
      if (changed) {
        setSidebarRefreshKey((k) => k + 1)
        setRunningTick((k) => k + 1)
      }
    },
    []
  )

  useEffect(() => {
    let disposed = false
    let unlisten: UnlistenFn | undefined
    listenPermissionRequests((payload) => {
      if (disposed) return
      const run = runningSessionsRef.current.get(payload.session_id)
      if (!run || !permissionReceiptsRef.current.claim(payload.session_id, payload.request_id)) return
      const enqueue = () => {
        if (runningSessionsRef.current.get(payload.session_id) !== run
          || !permissionReceiptsRef.current.isPending(payload.session_id, payload.request_id)) return
        run.publication?.immediate()
        run.permissionSince ??= Date.now()
        run.pendingPermissionRequestIds.add(payload.request_id)
        setPermissionRequests((cur) =>
          cur.some((p) => p.session_id === payload.session_id && p.request_id === payload.request_id)
            ? cur
            : [...cur, payload]
        )
        setSidebarRefreshKey((k) => k + 1)
        setRunningTick((k) => k + 1)
      }
      const autoApproval = autoApprovePermissionRequest(payload, run.launchPermissionMode)
      const response = autoApproval?.response ?? (findPermissionMemoryMatch(payload)
        ? buildPermissionAllowResponse(payload, "user_permanent") : null)
      if (!response) {
        enqueue()
        return
      }
      void resolvePermissionRequest({
        sessionId: payload.session_id,
        requestId: payload.request_id,
        transport: payload.transport ?? null,
        response
      }).then(() => settlePermissionRequest(payload.session_id, payload.request_id)).catch((error) => {
        toast.error(`自动处理权限请求失败: ${String(error)}`)
        enqueue()
      })
    })
      .then((u) => {
        if (disposed) u()
        else unlisten = u
      })
      .catch((e) => toast.error(`权限监听启动失败: ${String(e)}`))
    return () => { disposed = true; unlisten?.() }
  }, [settlePermissionRequest])

  return {
    inputConfirmation, confirmInputAction, settleInputAction, pendingClaudeWorkspaceTrust,
    settleClaudeWorkspaceTrust, ensureClaudeWorkspaceTrust, trustPendingClaudeWorkspace,
    settlePermissionRequest
  }
}
