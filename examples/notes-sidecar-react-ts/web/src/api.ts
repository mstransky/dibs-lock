// web/src/api.ts
export const who = { "x-user": "alice", "x-user-kind": "human" }; // replace with your real session; the backend must not trust these

export async function call(method: string, path: string, body?: unknown, headers: Record<string, string> = {}) {
  const r = await fetch(path, {
    method,
    headers: { "content-type": "application/json", ...who, ...headers },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return { status: r.status, body: await r.json().catch(() => null) };
}

/** What a screen offers so withDibs can wrap it. All optional: without the wrapper the screen behaves as before. */
export type EditGate = {
  canEdit?: boolean;                        // false while someone else is editing
  onStartEdit?: () => Promise<boolean>;     // false: the claim was refused, do not open the editor
  onEndEdit?: () => void;                   // after save or cancel
};
