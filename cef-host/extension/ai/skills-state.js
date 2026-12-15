import { arr, chars, nonNegInt, str } from "./shared.js";

// ---- skills (shape: docs/CEF_C12_SKILLS.md) ----------------------------------------------

const SKILL = { name: 32, title: 80, description: 200, hint: 60, instructions: 6000, importBytes: 200 * 1024, previewRows: 100 };
const SKILL_NAME_RE = /^[A-Za-z0-9가-힣-]+$/;
const SKILL_ORIGINS = { builtin: "내장", user: "직접", import: "가져옴" };

function normalizeSkills(raw) {
  const skills = raw && typeof raw === "object" && !Array.isArray(raw) ? raw : {};
  const time = (value) => (typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null);
  const result = skills.import && typeof skills.import === "object" && !Array.isArray(skills.import)
    ? {
      imported: nonNegInt(skills.import.imported) ? skills.import.imported : 0,
      skipped: nonNegInt(skills.import.skipped) ? skills.import.skipped : 0,
      refused: arr(skills.import.refused).filter((item) => typeof item === "string"),
    }
    : null;
  const seen = new Set();
  const items = [];
  for (const item of arr(skills.items)) {
    if (!item || typeof item !== "object" || typeof item.name !== "string" || item.name === "" || seen.has(item.name)) continue;
    seen.add(item.name);
    items.push({
      name: item.name, title: str(item.title), description: str(item.description), instructions: str(item.instructions),
      argument_hint: str(item.argument_hint), enabled: item.enabled === true,
      origin: item.origin === "builtin" || item.origin === "import" ? item.origin : "user", updated_at_ms: time(item.updated_at_ms),
    });
    if (items.length >= 200) break;
  }
  return { items, import: result, error: str(skills.error) };
}

// First problem with a skill name, or "" when it is fine (the core stays the final judge).
function skillNameProblem(name) {
  if (name === "") return "이름을 입력해 주세요.";
  if (/\s/.test(name)) return "이름에는 공백을 쓸 수 없습니다.";
  if (chars(name) > SKILL.name) return `이름은 ${SKILL.name}자까지 쓸 수 있습니다.`;
  if (!SKILL_NAME_RE.test(name)) return "이름은 한글·영문·숫자·-만 쓸 수 있습니다.";
  return "";
}

// Reads the text of a skill import file without sending anything: what the user is about to import.
function parseSkillImport(text) {
  const raw = String(text);
  if (raw.trim() === "") return { error: "가져올 JSON을 붙여 넣거나 파일을 골라 주세요.", entries: [], invalid: 0 };
  let bytes = raw.length;
  try { bytes = new TextEncoder().encode(raw).length; } catch { /* keep the character count */ }
  if (bytes > SKILL.importBytes) return { error: `가져오기 글은 ${SKILL.importBytes / 1024}KB까지 보낼 수 있습니다.`, entries: [], invalid: 0 };
  let data;
  try { data = JSON.parse(raw); } catch { return { error: "올바른 JSON이 아닙니다.", entries: [], invalid: 0 }; }
  const list = Array.isArray(data) ? data : data && typeof data === "object" ? [data] : null;
  if (list === null) return { error: "스킬 하나 또는 스킬 배열이어야 합니다.", entries: [], invalid: 0 };
  const entries = [];
  let invalid = 0;
  for (const item of list) {
    if (item && typeof item === "object" && !Array.isArray(item) && typeof item.name === "string" && item.name.trim() !== "") entries.push({ name: item.name, title: str(item.title) });
    else invalid += 1;
  }
  if (!entries.length) return { error: "스킬로 읽을 수 있는 항목이 없습니다.", entries, invalid };
  return { error: "", entries, invalid };
}

export { SKILL, SKILL_ORIGINS, normalizeSkills, parseSkillImport, skillNameProblem };
