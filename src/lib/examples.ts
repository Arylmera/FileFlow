// Worked examples shown under template fields, so the user sees what a
// layout/rename/album template produces before saving it.

/** Put sample values in the tokens every template accepts. */
const fill = (template: string, name: string) =>
  template
    .replace(/\{time\}/g, "140322")
    .replace(/\{camera\}/g, "ILCE-7M4")
    .replace(/\{year\}/g, "2026")
    .replace(/\{date\}/g, "2026-06-20")
    .replace(/\{name\}/g, name);

/** The folder path a template renders to: trimmed segments, empty ones dropped. */
const fillPath = (template: string, name: string) =>
  fill(template, name)
    .split("/")
    .map((s) => s.trim())
    .filter(Boolean)
    .join("/");

/** A worked example of the folder a layout template produces. */
export const layoutExample = (template: string) => `${fillPath(template, "Holiday")}/DSC0001.ARW`;

/** A worked example of where a folder-move rule lands a file. */
export function folderExample(template: string): string {
  const folder = fillPath(template, "");
  return folder ? `${folder}/file.jpg` : "file.jpg";
}

/** A worked example of the filename a rename template produces (extension always kept). */
export function filenameExample(template: string): string {
  if (!template.trim()) return "DSC0001.ARW (unchanged)";
  const stem =
    fill(template, "Holiday")
      .replace(/\{orig\}/g, "DSC0001")
      .replace(/\{seq\}/g, "0001")
      .replace(/\//g, "-")
      .trim() || "0001";
  return `${stem}.ARW`;
}

/** A worked example of the album name a date template produces. */
export const albumExample = (template: string, name = "") => fillPath(template, name) || "Imported";
