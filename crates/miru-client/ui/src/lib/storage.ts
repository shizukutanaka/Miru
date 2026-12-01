/**
 * Guarded localStorage access.
 *
 * localStorage can throw on access in storage-blocked environments
 * (WebView with storage disabled, privacy modes, sandboxed frames).
 * i18n.ts already guards its own accesses; route every other access
 * through these helpers so a blocked storage degrades to "nothing
 * stored" instead of killing the screen that touched it.
 */

/** Read a value, returning null when storage is unavailable or the key is absent. */
export function storageGet(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

/** Write a value, silently doing nothing when storage is unavailable. */
export function storageSet(key: string, value: string): void {
  try {
    localStorage.setItem(key, value);
  } catch {
    // Persistence is best-effort; the caller's action must still proceed.
  }
}
