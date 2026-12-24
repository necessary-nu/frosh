/** @jsxRuntime automatic */
/** @jsxImportSource react */
import { useEffect, useState } from "react";

export default function ReactNote({ label }: { label: string }) {
  const [first] = useState(label);
  const [clicks, setClicks] = useState(0);
  useEffect(() => () => void ((globalThis as any).__leftNotes ??= []).push(first), []);
  return (
    <>
      <button type="button" onClick={() => setClicks(clicks + 1)}>
        {`${label}, first ${first}, ${clicks} clicks`}
      </button>
      <input aria-label="note" />
    </>
  );
}
