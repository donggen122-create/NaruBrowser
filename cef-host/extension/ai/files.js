import { str } from "./shared.js";

// ---- file / image upload checks (docs/CEF_C11_FILES.md) ----------------------------------
const FILE_LIMITS = { text: 1048576, image: 5 * 1048576, absolute: 8 * 1048576, images: 3, items: 5 };
const TEXT_EXTS = ["txt", "md", "csv", "tsv", "json", "xml", "yaml", "yml", "log", "html", "css", "js", "ts", "py", "rs", "java", "c", "cpp", "h", "go", "sh", "ps1", "sql"];
const IMAGE_EXTS = ["png", "jpg", "jpeg", "webp", "gif"];
const IMAGE_MIMES = { "image/png": "png", "image/jpeg": "jpg", "image/webp": "webp", "image/gif": "gif" };
const FILE_ACCEPT = [...TEXT_EXTS, ...IMAGE_EXTS].map((ext) => `.${ext}`).concat(Object.keys(IMAGE_MIMES)).join(",");
const fileExt = (name) => { const i = name.lastIndexOf("."); return i > 0 || (i === 0 && name.length > 1) ? name.slice(i + 1).toLowerCase() : ""; };

// "image" | "text" | null from the file name and the browser's MIME type.
function fileKind(file) {
  const ext = fileExt(str(file && file.name));
  const mime = str(file && file.type).toLowerCase();
  if (IMAGE_EXTS.includes(ext) || Object.prototype.hasOwnProperty.call(IMAGE_MIMES, mime)) return "image";
  if (TEXT_EXTS.includes(ext)) return "text";
  return null;
}

// Name sent to the host: a pasted image without an extension gets one from its MIME type.
function uploadName(file) {
  const name = str(file && file.name) || "image";
  if (fileKind(file) === "image" && !IMAGE_EXTS.includes(fileExt(name))) return `${name}.${IMAGE_MIMES[str(file.type).toLowerCase()] || "png"}`;
  return name;
}

// Returns a Korean refusal or "" when the file may be uploaded. `have` = {items, images}.
function checkAttachFile(file, have) {
  const name = uploadName(file);
  const size = Number.isFinite(file && file.size) ? file.size : 0;
  const kind = fileKind(file);
  let why = "";
  if (size <= 0) why = "비어 있는 파일입니다.";
  else if (size > FILE_LIMITS.absolute) why = "8MB를 넘는 파일은 올릴 수 없습니다.";
  else if (!kind) why = "지원하지 않는 형식입니다. 글 파일과 PNG·JPEG·WebP·GIF 이미지만 첨부할 수 있습니다.";
  else if (kind === "text" && size > FILE_LIMITS.text) why = "글 파일은 1MB까지 첨부할 수 있습니다.";
  else if (kind === "image" && size > FILE_LIMITS.image) why = "이미지는 5MB까지 첨부할 수 있습니다.";
  else if (have.items >= FILE_LIMITS.items) why = "첨부는 5개까지 붙일 수 있습니다.";
  else if (kind === "image" && have.images >= FILE_LIMITS.images) why = "이미지는 3장까지 붙일 수 있습니다.";
  return why ? `${name}: ${why}` : "";
}

export { FILE_ACCEPT, FILE_LIMITS, checkAttachFile, fileKind, uploadName };
