import { useRef, useCallback } from "react"
import { toast } from "sonner"
import {
  reviewSnapshotStart, reviewSnapshotFreeze, reviewSnapshotFinish, reviewSnapshotCancel,
  patchSessionSidecar
} from "@/lib/ipc"
import { RunReviewLifecycle } from "@/lib/runReviewLifecycle"
import { shouldSyncRunReviewToConversation } from "@/lib/reviewDiffs"
import type { RunningSession } from "@/session/types"
import type { SessionState } from "@/session/useSessionState"

export type SessionReview = ReturnType<typeof useSessionReview>

export function useSessionReview(session: SessionState) {
  const {
    setSidebarRefreshKey, setRunningTick, setReviewDiffs, selectedSessionIdRef, activeRuntimeIdRef,
    runningSessionsRef
  } = session

  const reviewPersistenceRef = useRef(new Map<string, Promise<void>>())
  const persistReviewDiffs = useCallback((run: RunningSession) => {
    const sid = run.jsonlSessionId
    if (!sid) return
    const key = `${run.project.cwd}::${sid}`
    const pending = (reviewPersistenceRef.current.get(key) ?? Promise.resolve()).catch(() => {}).then(async () => {
      await patchSessionSidecar(run.project.cwd, sid, { reviewDiffs: run.owner.reviewDiffs })
      setSidebarRefreshKey((tick) => tick + 1)
    })
    reviewPersistenceRef.current.set(key, pending)
    void pending.catch((error) => toast.error(`保存文件 diff 记录失败: ${String(error)}`)).finally(() => {
      if (reviewPersistenceRef.current.get(key) === pending) reviewPersistenceRef.current.delete(key)
    })
  }, [])

  const createRunReview = useCallback((run: RunningSession) => new RunReviewLifecycle(run.project.cwd, {
    start: reviewSnapshotStart, freeze: reviewSnapshotFreeze, finish: reviewSnapshotFinish, cancel: reviewSnapshotCancel,
    changed: (status) => { run.reviewStatus = status; setRunningTick((tick) => tick + 1) },
    publish: (review) => {
      // The owner is canonical across runtime restarts. Reserve at the result
      // boundary, then replace by immutable round ID regardless of finish order.
      const history = run.owner.reviewDiffs
      run.owner.reviewDiffs = history.some((item) => item.id === review.id)
        ? history.map((item) => item.id === review.id ? review : item)
        : [...history, review]
      run.reviewDiffs = run.owner.reviewDiffs
      const currentRun = run.owner.runtimeId ? runningSessionsRef.current.get(run.owner.runtimeId) : undefined
      if (currentRun) currentRun.reviewDiffs = run.owner.reviewDiffs
      if (shouldSyncRunReviewToConversation(activeRuntimeIdRef.current, run.runtimeId,
        selectedSessionIdRef.current, run.jsonlSessionId)) setReviewDiffs(run.owner.reviewDiffs)
      persistReviewDiffs(run)
      setRunningTick((tick) => tick + 1)
    }
  }), [persistReviewDiffs])

  const beginRunReview = useCallback(async (run: RunningSession | null): Promise<void> => {
    if (run && !run.reviewUnreliableReason) await run.reviewLifecycle?.begin()
  }, [])
  const finishRunReview = useCallback((run: RunningSession): Promise<void> =>
    run.reviewLifecycle?.freeze() ?? Promise.resolve(), [])
  const discardRunReview = useCallback(async (run: RunningSession | null, archive = false, all = false) => {
    await run?.reviewLifecycle?.discard("本轮文件审查已取消，覆盖范围未确认", archive, all)
  }, [])

  return { createRunReview, beginRunReview, finishRunReview, discardRunReview }
}
