import { listFiles, pathExists, resolveLocalPath, type LocalPathInfo } from "@/lib/ipc"
import { basename, parseLocalFileReference, type LocalFileReference } from "@/lib/localPath"
import { relPath, sameDisplayPath } from "@/lib/diff"
import type { UIBlock } from "@/types/ui"

const STATUS_CACHE_MS = 2_000
const STATUS_CACHE_LIMIT = 256
const cache = new Map<string, { info: LocalPathInfo; loadedAt: number }>()
const requests = new Map<string, Promise<LocalPathInfo>>()

/** Called only on explicit open/menu intent, never while parsing streaming text. */
export function loadLocalFileStatus(reference: LocalFileReference): Promise<LocalPathInfo> {
  const key = reference.path
  const cached = cache.get(key)
  if (cached && Date.now() - cached.loadedAt < STATUS_CACHE_MS) return Promise.resolve(cached.info)
  const pending = requests.get(key)
  if (pending) return pending
  const request = (async () => {
    const path = /^~[\\/]/.test(key) ? await resolveLocalPath(key) : key
    const info = await pathExists(path, true)
    cache.delete(key)
    cache.set(key, { info, loadedAt: Date.now() })
    if (cache.size > STATUS_CACHE_LIMIT) cache.delete(cache.keys().next().value!)
    return info
  })().finally(() => requests.delete(key))
  requests.set(key, request)
  return request
}

export interface TurnFiles {
  steps?: readonly { block: UIBlock }[]
  files?: readonly { path: string }[]
}

function matchingTurnPaths(root: string, name: string, { steps, files }: TurnFiles): string[] {
  const paths: string[] = []
  const add = (value: unknown) => {
    if (typeof value !== "string" || !sameDisplayPath(basename(value), name, root)) return
    const path = parseLocalFileReference(value, { source: "git", cwd: root })?.path
    if (!path || sameDisplayPath(relPath(path, root), path, root) || paths.some((other) => sameDisplayPath(path, other, root))) return
    paths.push(path)
  }
  files?.forEach((file) => add(file.path))
  for (const { block } of steps ?? []) {
    if (block.type === "tool_result" && !block.isError) {
      const output = block.toolUseResult as { filePath?: unknown; file?: { filePath?: unknown } } | undefined
      add(output?.filePath ?? output?.file?.filePath)
    }
    if (block.type === "tool_use" && /^(Read|Write|Edit|MultiEdit|NotebookEdit)$/.test(block.toolName ?? "")) {
      const input = block.toolInput as { file_path?: unknown; notebook_path?: unknown } | undefined
      add(input?.file_path ?? input?.notebook_path)
    }
  }
  return paths
}

/** Short names are relative to the current answer. Do not redirect explicit paths or deleted files. */
export async function resolveFileIntent(reference: LocalFileReference, turn: TurnFiles): Promise<LocalPathInfo | LocalPathInfo[]> {
  const root = reference.searchRoot
  if (!root) return loadLocalFileStatus(reference)
  const name = basename(reference.path)
  const paths = matchingTurnPaths(root, name, turn)
  if (paths.length) {
    const known = await Promise.all(paths.map((path) => loadLocalFileStatus({ ...reference, path })))
    const existing = known.filter((info) => info.kind === "file")
    const candidates = existing.length ? existing : known
    return candidates.length === 1 ? candidates[0] : candidates
  }
  const direct = await loadLocalFileStatus(reference)
  if (direct.exists) return direct
  const matches = await listFiles(root, name, true)
  if (!matches.length) return direct
  if (matches.length === 1) return loadLocalFileStatus({ ...reference, path: matches[0].path })
  return matches.map(({ path }) => ({ path, exists: true, kind: "file" }))
}

export function localFileUnavailableReason(info: LocalPathInfo | null, error?: string | null): string | null {
  if (error) return `无法检查路径：${error}`
  if (!info) return "正在检查本地路径…"
  if (!info.exists) return "路径已删除或当前不可用；仍可复制路径"
  if (info.kind === "other") return "此路径不是常规文件或目录"
  return null
}
