// web/src/advanced/AppAdvanced.tsx: the basic screen (with its edit gate) plus the live panel
import { useCallback, useState } from "react";
import { Note } from "../Note";
import { withDibs } from "../withDibs";
import { QueuePanel } from "./QueuePanel";
import { useLive } from "./useLive";

const NoteWithDibs = withDibs(Note);

export default function AppAdvanced() {
  const id = "1";
  const [tick, setTick] = useState(0);                      // bumps when someone else saved: the note screen remounts and re-reads
  const live = useLive(id, useCallback(() => setTick((t) => t + 1), []));
  return (
    <div style={{ display: "grid", gridTemplateColumns: "2fr 1fr", gap: 16 }}>
      <NoteWithDibs key={tick} id={id} />
      <QueuePanel id={id} live={live} />
    </div>
  );
}
