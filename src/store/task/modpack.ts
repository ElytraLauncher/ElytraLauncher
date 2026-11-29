// 整合包安装入口（薄封装 install_modpack）：后端按来源分流——local 直读用户选定文件，online 走多源下载并缓存到 config_dir()/modpacks；格式由后端嗅探（Modrinth / CurseForge / MultiMC / HMCL / MCBBS / PCL / 完整目录），前端不询问。
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { reactive } from "vue";
import { errMsg } from "../../utils/error";
import { showToast } from "../../utils/toast";
import { activePath } from "../config/gameDirs";
import { registerTaskName, registerTaskScope } from "./download";
import { t } from "../../i18n";

/** 与领域层 `sanitize_fs_name` 同规则：非法字符替换、去尾部点、保留名/空名回退。 */
const RESERVED_NAMES = [
  "CON", "PRN", "AUX", "NUL",
  "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
  "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];
const INVALID_NAME_CHARS = "<>:\"/\\|?*";

function sanitizeFsName(name: string, fallback: string): string {
  let cleaned = "";
  for (const c of name) {
    const code = c.codePointAt(0) ?? 0;
    cleaned += INVALID_NAME_CHARS.includes(c) || code < 0x20 || (code >= 0x7f && code <= 0x9f)
      ? "_"
      : c;
  }
  const trimmed = cleaned.trim();
  const noTailDot = trimmed.endsWith(".") ? trimmed.slice(0, -1) : trimmed;
  if (!noTailDot || /^_+$/.test(noTailDot)) return fallback;
  if (RESERVED_NAMES.some(r => r.toLowerCase() === noTailDot.toLowerCase())) return fallback;
  return noTailDot;
}

/** 整合包来源（镜像 Rust `game::modpack::PackSource`，serde tag = "type"）。 */
export type ModpackSource =
  | { type: "local"; path: string }
  | { type: "online"; url: string; sha1?: string; size?: number };

/** 安装目标（镜像 Rust `game::modpack::ModpackTarget`，serde tag = "mode"）。 */
export type ModpackTarget =
  | { mode: "auto" }
  | { mode: "existing"; dir_name: string }
  | { mode: "new" };

export interface ModpackInstallRequest {
  name: string;
  source: ModpackSource;
  icon_url?: string | null;
  target?: ModpackTarget;
}

export interface ModpackLoader {
  kind: string;
  version: string;
}

export interface PackInspection {
  name: string;
  version: string;
  mc_version: string;
  loader: ModpackLoader | null;
  optifine: string | null;
  display_name: string;
  identity: string;
}

export type ModpackMatchKind = "source" | "name" | "identity";

export interface LocalModpackInspection {
  inspection: PackInspection;
  cache_key: string;
  matched: { dir_name: string; kind: ModpackMatchKind } | null;
}

export type ModpackChoiceMode = "update" | "new" | null;

/** 等待用户选择更新/新建；由全局 ModpackChoiceDialog 消费。 */
export const modpackChoice = reactive({
  open: false,
  inspection: null as PackInspection | null,
  existing: "",
  kind: "source" as ModpackMatchKind,
  resolve: null as ((mode: ModpackChoiceMode) => void) | null,
});

export function resolveModpackChoice(mode: ModpackChoiceMode) {
  const resolve = modpackChoice.resolve;
  modpackChoice.open = false;
  modpackChoice.resolve = null;
  resolve?.(mode);
}

function askModpackChoice(match: LocalModpackInspection): Promise<ModpackChoiceMode> {
  // vue-tsc 的 lib target 未声明 Promise.withResolvers；这里用构造器保存 resolver。
  return new Promise((resolve) => {
    modpackChoice.inspection = match.inspection;
    modpackChoice.existing = match.matched?.dir_name ?? "";
    modpackChoice.kind = match.matched?.kind ?? "source";
    modpackChoice.resolve = resolve;
    modpackChoice.open = true;
  });
}

export async function installModpack(
  request: ModpackInstallRequest,
  scopeName?: string,
): Promise<string> {
  const taskId = await invoke<string>("install_modpack", { request });
  registerTaskName(taskId, request.name);
  // 版本目录由包内清单决定；scopeName 用于启动保护与任务完成后的选中。
  registerTaskScope(taskId, {
    gameDir: activePath.value,
    version: sanitizeFsName(scopeName ?? request.name, "modpack"),
    prefix: true,
  });
  return taskId;
}

export async function importLocalModpack(): Promise<string | null> {
  try {
    const path = await open({
      multiple: false,
      filters: [{ name: t("task.modpack.filter"), extensions: ["mrpack", "zip"] }],
    });
    if (!path) return null;
    // 展示名取文件名去扩展名（后端任务卡/缓存键同用该名称；实例名由包内清单决定）
    const fileName = String(path).split(/[\\/]/).pop() ?? t("task.modpack.defaultName");
    const name = fileName.replace(/\.(mrpack|zip)$/i, "") || t("task.modpack.defaultName");
    const inspected = await invoke<LocalModpackInspection>("inspect_local_modpack", {
      path: String(path),
    });
    let target: ModpackTarget = { mode: "auto" };
    let scope = inspected.inspection.display_name;
    if (inspected.matched) {
      const mode = await askModpackChoice(inspected);
      if (!mode) return null;
      if (mode === "new") {
        target = { mode: "new" };
        scope = inspected.inspection.display_name;
      } else if (inspected.matched.kind === "source") {
        // 同源复用走 Auto：领域层按标记更新目录名
        target = { mode: "auto" };
        scope = inspected.inspection.display_name;
      } else {
        target = { mode: "existing", dir_name: inspected.matched.dir_name };
        scope = inspected.matched.dir_name;
      }
    }
    await installModpack(
      { name, source: { type: "local", path: String(path) }, target },
      scope,
    );
    showToast(t("task.modpack.submitted"));
    return inspected.inspection.display_name;
  } catch (e) {
    showToast(errMsg(e));
    return null;
  }
}
