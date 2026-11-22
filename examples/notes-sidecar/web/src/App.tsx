// web/src/App.tsx
import { Note } from "./Note";
import { withDibs } from "./withDibs";

const NoteWithDibs = withDibs(Note);   // remove this line and render <Note id="1" /> to go back to the plain app

export default function App() {
  return <NoteWithDibs id="1" />;
}
