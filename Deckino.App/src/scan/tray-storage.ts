// The first line is a complete snapshot (also the old file format). Each subsequent
// line is one appended scan. Edits, removals and startup compact back to a snapshot.
export function appendRecord(card: object): string {
  return '\n' + JSON.stringify(card);
}

export function decodeTray<T>(contents: string): T[] {
  const lines = contents.split('\n');
  const rows: unknown = JSON.parse(lines[0]);
  if (!Array.isArray(rows)) throw new Error('Invalid tray snapshot');
  for (let i = 1; i < lines.length; i++) {
    try {
      const row = JSON.parse(lines[i]);
      if (!row || typeof row !== 'object' || Array.isArray(row)) throw new Error('Invalid scan');
      rows.push(row);
    } catch (error) {
      // A kill while appending can truncate only the last scan.
      if (i !== lines.length - 1 || !(error instanceof SyntaxError)) throw error;
    }
  }
  return rows;
}
