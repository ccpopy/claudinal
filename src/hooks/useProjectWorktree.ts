import { useCallback, useEffect, useLayoutEffect, useReducer, useRef, useState } from "react"
import { gitWorktreeStatus, worktreeDiff, type GitWorktreeStatus, type WorktreeDiff } from "@/lib/ipc"

/** A worktree belongs to a project, even when a previous session is still finishing. */
export function useProjectWorktree(cwd: string | undefined, sessionId: string | null, refreshKey: number, showDiff: boolean) {
  const [gitStatus, setGitStatus] = useState<GitWorktreeStatus | null>(null)
  const [diffPatch, setDiffPatch] = useState<WorktreeDiff | null>(null)
  const [diffPatchLoading, setDiffPatchLoading] = useState(false)
  const [diffPatchError, setDiffPatchError] = useState<string | null>(null)
  const [diffRevision, refreshWorktreeDiff] = useReducer((value: number) => value + 1, 0)
  const activeCwd = useRef(cwd)

  useLayoutEffect(() => {
    activeCwd.current = cwd
    setGitStatus(null)
    setDiffPatch(null)
    setDiffPatchError(null)
  }, [cwd])

  const acceptGitStatus = useCallback((status: GitWorktreeStatus) => {
    if (activeCwd.current === cwd) setGitStatus(status)
  }, [cwd])

  useEffect(() => {
    if (!cwd) return
    let cancelled = false
    void gitWorktreeStatus(cwd).then(
      (status) => { if (!cancelled) setGitStatus(status) },
      () => { if (!cancelled) setGitStatus(null) }
    )
    return () => { cancelled = true }
  }, [cwd, sessionId, refreshKey])

  useEffect(() => {
    if (!cwd || !showDiff) {
      setDiffPatchLoading(false)
      return
    }
    let cancelled = false
    setDiffPatchLoading(true)
    void worktreeDiff(cwd).then((patch) => {
      if (cancelled) return
      setDiffPatch(patch)
      setDiffPatchError(null)
    }, (error) => {
      if (cancelled) return
      setDiffPatch(null)
      setDiffPatchError(String(error))
    }).finally(() => { if (!cancelled) setDiffPatchLoading(false) })
    return () => { cancelled = true }
  }, [cwd, showDiff, refreshKey, diffRevision])

  return { gitStatus, acceptGitStatus, diffPatch, diffPatchLoading, diffPatchError, refreshWorktreeDiff }
}
