import { useRef, useCallback } from "react"
import { toast } from "sonner"
import { generateSessionTitle } from "@/lib/ipc"
import { loadSettings } from "@/lib/settings"
import { claimSessionTitleAttempt, getGeneratedSessionTitle, getSessionTitle, setGeneratedSessionTitle } from "@/lib/sessionTitles"
import { generateTitleWithFallback, titleConversationExcerpt } from "@/lib/sessionTitleGeneration"
import { completionPreview, notifyCompletion, setUnreadBadge } from "@/lib/completionNotice"
import { detectNetworkError, type NetworkErrorTopic } from "@/lib/networkErrorHints"
import type { RunningSession } from "@/session/types"
import type { SessionState } from "@/session/useSessionState"

export type SessionFeedback = ReturnType<typeof useSessionFeedback>

export function useSessionFeedback(session: SessionState) {
  const { setSidebarRefreshKey, setRunningTick, runningSessionsRef } = session

  // 同一会话同一类网络错误在 NETWORK_TOAST_THROTTLE_MS 内只弹一次，
  // 避免代理失效后 stderr 持续刷屏。
  const networkToastTimestampsRef = useRef<
    Map<string, Map<NetworkErrorTopic, number>>
  >(new Map())
  const NETWORK_TOAST_THROTTLE_MS = 30_000
  // openSettings 定义在更下方，用 ref 中转避免 useCallback 依赖循环。
  const openSettingsRef = useRef<(section?: string) => void>(() => {})

  const reportNetworkError = useCallback(
    (
      runtimeId: string,
      source: "stderr" | "result" | "proxy",
      raw: string | null | undefined
    ) => {
      const hit = detectNetworkError(raw)
      if (!hit) return
      let perSession = networkToastTimestampsRef.current.get(runtimeId)
      if (!perSession) {
        perSession = new Map()
        networkToastTimestampsRef.current.set(runtimeId, perSession)
      }
      const now = Date.now()
      const lastAt = perSession.get(hit.topic) ?? 0
      if (now - lastAt < NETWORK_TOAST_THROTTLE_MS) return
      perSession.set(hit.topic, now)
      const sourceInfo =
        source === "stderr"
          ? { label: "CLI", settingsSection: "network", actionLabel: "网络设置" }
          : source === "proxy"
            ? {
                label: "第三方 API 本地代理",
                settingsSection: "third-party-api",
                actionLabel: "第三方 API"
              }
            : { label: "结果", settingsSection: "network", actionLabel: "网络设置" }
      toast.error(hit.summary, {
        description: `${hit.toastHint}来源：${sourceInfo.label}`,
        duration: 9_000,
        action: {
          label: sourceInfo.actionLabel,
          onClick: () => openSettingsRef.current(sourceInfo.settingsSection)
        }
      })
    },
    []
  )

  // 会话完成通知：记录"完成时未在查看"的会话，任务栏角标显示其数量
  const unreadCompletionsRef = useRef(new Set<string>())
  const syncUnreadBadge = useCallback(() => {
    void setUnreadBadge(unreadCompletionsRef.current.size).catch((e) => console.warn("更新任务栏角标失败:", e))
  }, [])
  /** 当前查看的会话（project::sessionId），每次渲染更新 */
  const viewedSessionKeyRef = useRef<string | null>(null)
  const noteCompletion = useCallback((sessionKey: string, projectName: string, isError: boolean, result: unknown) => {
    if (!loadSettings().completionNotify) return
    const focused = document.hasFocus()
    if (focused && viewedSessionKeyRef.current === sessionKey) return
    unreadCompletionsRef.current.add(sessionKey)
    syncUnreadBadge()
    if (!focused) {
      void notifyCompletion(isError ? "会话出错" : "会话已完成", [projectName, completionPreview(result)].filter(Boolean).join(" · "))
        .catch((e) => console.warn("发送完成通知失败:", e))
    }
  }, [syncUnreadBadge])

  // CLI -p runs never get a generated title; ask a small model once per session.
  const titleAttemptsRef = useRef(new Set<string>())
  const maybeGenerateSessionTitle = useCallback((run: RunningSession, sessionId: string) => {
    const attemptKey = JSON.stringify([run.project.cwd, sessionId])
    if (!loadSettings().autoSessionTitle || titleAttemptsRef.current.has(attemptKey)) return
    if (getSessionTitle(sessionId) || getGeneratedSessionTitle(sessionId, run.project.cwd)) return
    if (run.selectedSessionMeta?.id === sessionId && run.selectedSessionMeta.ai_title?.trim()) return
    const excerpt = titleConversationExcerpt(run.state.entries)
    if (!excerpt) return
    if (!claimSessionTitleAttempt(sessionId, run.project.cwd)) return
    titleAttemptsRef.current.add(attemptKey)
    void generateTitleWithFallback(run.titleModels, (model) => generateSessionTitle(run.runtimeId, excerpt, model)).then((title) => {
      // A rename made while the request ran must not be overwritten.
      if (!title || getSessionTitle(sessionId) || loadSettings().autoSessionTitle === false
        || runningSessionsRef.current.get(run.runtimeId) !== run) return
      setGeneratedSessionTitle(sessionId, title, run.project.cwd)
      setSidebarRefreshKey((key) => key + 1)
      setRunningTick((tick) => tick + 1)
    })
  }, [])

  return {
    networkToastTimestampsRef, openSettingsRef, reportNetworkError, unreadCompletionsRef,
    syncUnreadBadge, viewedSessionKeyRef, noteCompletion, maybeGenerateSessionTitle
  }
}
