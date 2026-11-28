/** `turnSeq` per session of the turn whose first artifact already opened (or was dismissed): auto-open once per turn. */
export const handledArtifacts = new Map<string, number | undefined>()

/** A deleted chat's once-per-turn mark goes with it (`App`'s `SessionDeleted`). */
export function forgetArtifact(session: string): void {
  handledArtifacts.delete(session)
}
