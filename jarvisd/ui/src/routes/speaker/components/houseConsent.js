export function newPeopleDraft(recipient) {
  return { id: recipient.id, voices: false, personal: false };
}

export async function savePeopleDraft(run, recipient, draft) {
  if (!draft || draft.id !== recipient.id) return false;
  return run("sync_people", "on", recipient, {
    voices: draft.voices === true,
    personal: draft.personal === true,
  });
}
