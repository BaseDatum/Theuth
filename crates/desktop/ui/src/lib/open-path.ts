import { invoke } from '@tauri-apps/api/core'
import { openPath as openerPath } from '@tauri-apps/plugin-opener'
import { isDesktop } from '@/lib/platform'

/**
 * Open one of theuth's own directories — `<dataDir>/plugins/<name>`, a cell's run folder, the artifact
 * directory — in the OS file manager.
 *
 * On the desktop shell `open_path` (`crates/desktop/src/open_path.rs`) checks the path against the
 * data-dir roots and, when it refuses, names the path and every root it was checked against: the
 * opener plugin's own refusal (`Not allowed to open path …`) names the path alone. Mobile has no
 * data-dir roots to check and keeps the plugin's route.
 */
export const openPath = (path: string): Promise<void> =>
  isDesktop() ? invoke('open_path', { path }) : openerPath(path)
