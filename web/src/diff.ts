// A line diff, for a resubmitted result against the one before it (design
// decision 13, "Reviews show what changed"). Results are short, so a plain
// longest-common-subsequence table is enough; past a size it would be slow,
// the diff says every line changed rather than hang the page.

export type DiffSign = " " | "+" | "-";

export interface DiffLine {
  sign: DiffSign;
  text: string;
}

/** Past this many cells (lines before × lines after), no table is built. */
export const MAX_CELLS = 4_000_000;

/** The lines of `before` and `after`, each kept, removed or added, in order. */
export function lineDiff(before: string, after: string): DiffLine[] {
  const a = splitLines(before);
  const b = splitLines(after);
  // Lines both sides share at the start and the end need no table.
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }
  const head = a.slice(0, start).map((text): DiffLine => ({ sign: " ", text }));
  const tail = a.slice(endA).map((text): DiffLine => ({ sign: " ", text }));
  const midA = a.slice(start, endA);
  const midB = b.slice(start, endB);
  return [...head, ...middle(midA, midB), ...tail];
}

function middle(a: string[], b: string[]): DiffLine[] {
  const n = a.length;
  const m = b.length;
  if (n === 0) return b.map((text) => ({ sign: "+", text }));
  if (m === 0) return a.map((text) => ({ sign: "-", text }));
  if (n * m > MAX_CELLS) {
    return [...a.map((text): DiffLine => ({ sign: "-", text })), ...b.map((text): DiffLine => ({ sign: "+", text }))];
  }
  // lcs[i][j]: the longest common subsequence of a[i..] and b[j..].
  const width = m + 1;
  const lcs = new Uint32Array((n + 1) * width);
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      lcs[i * width + j] =
        a[i] === b[j]
          ? (lcs[(i + 1) * width + j + 1] ?? 0) + 1
          : Math.max(lcs[(i + 1) * width + j] ?? 0, lcs[i * width + j + 1] ?? 0);
    }
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    const ai = a[i] ?? "";
    const bj = b[j] ?? "";
    if (ai === bj) {
      out.push({ sign: " ", text: ai });
      i++;
      j++;
    } else if ((lcs[(i + 1) * width + j] ?? 0) >= (lcs[i * width + j + 1] ?? 0)) {
      out.push({ sign: "-", text: ai });
      i++;
    } else {
      out.push({ sign: "+", text: bj });
      j++;
    }
  }
  for (; i < n; i++) out.push({ sign: "-", text: a[i] ?? "" });
  for (; j < m; j++) out.push({ sign: "+", text: b[j] ?? "" });
  return out;
}

function splitLines(text: string): string[] {
  if (text === "") return [];
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  // A final newline ends the last line; it does not start another.
  if (lines.at(-1) === "") lines.pop();
  return lines;
}

/** How many lines were added and removed. */
export function diffStat(lines: readonly DiffLine[]): { added: number; removed: number } {
  let added = 0;
  let removed = 0;
  for (const line of lines) {
    if (line.sign === "+") added++;
    else if (line.sign === "-") removed++;
  }
  return { added, removed };
}
