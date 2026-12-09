const KEY = "claudecli.projects"

export interface Project {
  id: string
  cwd: string
  name: string
  lastUsedAt: number
  /** 临时对话：不绑定用户项目，cwd 为设置中的临时对话目录。 */
  kind?: "scratch"
}

export const SCRATCH_PROJECT_NAME = "临时对话"

export function isScratchProject(p: Pick<Project, "kind"> | null | undefined): boolean {
  return p?.kind === "scratch"
}

function load(): Project[] {
  try {
    const raw = localStorage.getItem(KEY)
    if (!raw) return []
    const arr = JSON.parse(raw)
    if (!Array.isArray(arr)) return []
    return arr as Project[]
  } catch {
    return []
  }
}

function save(list: Project[]) {
  localStorage.setItem(KEY, JSON.stringify(list))
}

function uuid(): string {
  if (typeof crypto !== "undefined" && "randomUUID" in crypto) {
    return crypto.randomUUID()
  }
  return `p-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
}

function basename(p: string): string {
  return p.split(/[\\/]/).filter(Boolean).pop() ?? p
}

function normalize(p: string): string {
  const path = p.startsWith("/") && !p.startsWith("//") ? p : p.replace(/\\/g, "/")
  const trimmed = path.replace(/\/+$/, "")
  if (/^[a-z]:$/i.test(trimmed)) return trimmed + "/"
  return trimmed || "/"
}

function projectPathKey(cwd: string): string {
  const path = normalize(cwd)
  return /^(?:[a-z]:\/|\/\/)/i.test(path) ? path.toLowerCase() : path
}

export function listProjects(): Project[] {
  // 存储数组按首次添加顺序追加；使用该顺序，避免 lastUsedAt 更新后重排。
  return load().reverse()
}

export function addProject(cwd: string, kind?: Project["kind"]): Project {
  const cwdNorm = normalize(cwd)
  const key = projectPathKey(cwdNorm)
  const list = load()
  const existing = list.find((p) => projectPathKey(p.cwd) === key)
  const project = existing ?? { id: uuid(), cwd: cwdNorm, name: basename(cwdNorm), lastUsedAt: 0 }
  project.cwd = normalize(project.cwd)
  project.lastUsedAt = Date.now()
  if (kind === "scratch") {
    for (const previous of list) {
      if (previous.kind === "scratch" && previous !== project) {
        delete previous.kind
        previous.name = basename(previous.cwd)
      }
    }
    project.kind = kind
    project.name = SCRATCH_PROJECT_NAME
  }
  if (!existing) list.push(project)
  save(list)
  return project
}

export function touchProject(id: string) {
  const list = load()
  const p = list.find((x) => x.id === id)
  if (p) {
    p.lastUsedAt = Date.now()
    save(list)
  }
}

export function removeProject(id: string) {
  save(load().filter((p) => p.id !== id))
}
