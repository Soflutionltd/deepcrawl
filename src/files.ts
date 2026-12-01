// File guard for deepcrawl_clone: where a copy may be written, and under which names.
//
// - The output folder must be new, empty, or a folder deepcrawl created before (it holds a marker file).
// - Every file is written strictly inside that folder: names come from the remote site, so they are
//   cleaned, and a symbolic link on the way is refused instead of followed.

import { closeSync, constants, existsSync, lstatSync, mkdirSync, openSync, readdirSync, realpathSync, writeFileSync } from "node:fs";
import { extname, isAbsolute, join, resolve, sep } from "node:path";

/** Marker file that tells a folder was created by deepcrawl_clone. */
export const CLONE_MARKER = ".deepcrawl-clone";

const MAX_SEGMENT_LENGTH = 200;

/**
 * Checks that `dir` may receive a clone and returns its real path. With `create`, the folder is
 * created when missing and the marker is written. Throws when `dir` is not absolute, is not a
 * folder, or holds files that deepcrawl did not put there (a home folder, a repository, a system folder).
 */
export function prepareOutputDir(dir: string, options: { create: boolean }): string {
  if (!isAbsolute(dir)) throw new Error(`Refused: outputDir must be an absolute path, not "${dir}".`);
  const target = resolve(dir);
  if (!existsSync(target)) {
    if (!options.create) return target;
    mkdirSync(target, { recursive: true });
  }
  const root = realpathSync(target);
  if (!lstatSync(root).isDirectory()) throw new Error(`Refused: outputDir ${root} is not a folder.`);
  const marker = join(root, CLONE_MARKER);
  const hasMarker = existsSync(marker) && lstatSync(marker).isFile();
  if (!hasMarker && readdirSync(root).length > 0) {
    throw new Error(
      `Refused: outputDir ${root} is not empty and was not created by deepcrawl (no ${CLONE_MARKER} file in it). Choose a new or empty folder.`,
    );
  }
  if (!hasMarker && options.create) writeFileSync(marker, "Folder created by deepcrawl_clone. Files in it are overwritten by later clones.\n", { flag: "wx" });
  return root;
}

/**
 * The relative path (with "/" separators) a URL is saved under: its path, without empty, "." and ".."
 * segments, without control characters, with "index.html" for a folder-like path.
 */
export function localPathForUrl(url: string): string {
  const segments = new URL(url).pathname
    .split("/")
    .map((segment) => segment.replace(/[\u0000-\u001f\u007f]/g, "").replace(/[?#&=\\:]/g, "_").slice(0, MAX_SEGMENT_LENGTH))
    .filter((segment) => segment !== "" && segment !== "." && segment !== "..")
    .map((segment) => (segment === CLONE_MARKER ? `_${segment}` : segment));
  const last = segments[segments.length - 1];
  if (last === undefined || !extname(last)) segments.push("index.html");
  return segments.join("/");
}

/**
 * Writes `data` at `relativePath` under `root` (a real path from prepareOutputDir). Throws, and
 * writes nothing, when the path would leave `root` or passes through a symbolic link.
 */
export function writeInside(root: string, relativePath: string, data: string | Buffer): void {
  const segments = relativePath.split("/");
  const full = resolve(root, ...segments);
  const plain = segments.every((segment) => segment !== "" && segment !== "." && segment !== "..");
  if (!plain || !full.startsWith(root + sep)) throw new Error(`Refused: "${relativePath}" is not a plain path inside the output folder.`);

  let current = root;
  for (const segment of segments.slice(0, -1)) {
    current = join(current, segment);
    const stat = lstatSync(current, { throwIfNoEntry: false });
    if (stat === undefined) mkdirSync(current);
    else if (!stat.isDirectory()) throw new Error(`Refused: "${relativePath}" passes through ${current}, which is not a plain folder.`);
  }
  const existing = lstatSync(full, { throwIfNoEntry: false });
  if (existing !== undefined && !existing.isFile()) throw new Error(`Refused: ${full} exists and is not a plain file.`);

  const descriptor = openSync(full, constants.O_WRONLY | constants.O_CREAT | constants.O_TRUNC | (constants.O_NOFOLLOW ?? 0), 0o644);
  try {
    writeFileSync(descriptor, data);
  } finally {
    closeSync(descriptor);
  }
}

const MAX_CSS_REFERENCE_LENGTH = 4096;

/**
 * The addresses inside the `url(...)` of a stylesheet or a style attribute, quotes removed.
 * Read with a bounded look-ahead instead of a regular expression: the text comes from the remote
 * site, and a pattern that backtracks takes minutes on a few megabytes of `url(` without a `)`.
 */
export function cssUrlReferences(css: string): string[] {
  const references: string[] = [];
  let from = 0;
  for (;;) {
    const open = css.indexOf("url(", from);
    if (open === -1) return references;
    const start = open + 4;
    const close = css.slice(start, start + MAX_CSS_REFERENCE_LENGTH).indexOf(")");
    if (close === -1) { from = start; continue; }
    const reference = css.slice(start, start + close).trim().replace(/^['"]|['"]$/g, "").trim();
    if (reference && !/\s/.test(reference)) references.push(reference);
    from = start + close + 1;
  }
}
