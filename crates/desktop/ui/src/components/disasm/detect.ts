// Which files open in the disassembly view. The engine's artifact kinds stay as they are (an executable is a `file`
// artifact); the view is chosen here by name, and an extensionless file is probed with `file_inspect` (a parse
// error then falls back to the download card).

import { extOf } from '@/lib/files'

/** Executables and libraries by extension: ELF, PE, Mach-O, wasm (`.com` and friends are probed instead). */
const KNOWN: Record<string, true> = { exe: true, dll: true, sys: true, efi: true, ocx: true, cpl: true, scr: true, drv: true, so: true, dylib: true, bundle: true, o: true, obj: true, ko: true, elf: true, axf: true, wasm: true, node: true }
/** Extensions shared with non-executables (a `.com` web page, a raw `.bin` image): shown only when the probe parses. */
const PROBE: Record<string, true> = { com: true, out: true, bin: true, prx: true }
const MIMES = /^application\/(x-executable|x-mach-binary|x-sharedlib|x-dosexec|x-msdownload|x-elf|wasm|vnd\.microsoft\.portable-executable)$/

/**
 * `yes`: open the disassembly view; `probe`: open it only when `file_inspect{format: binary}` parses the file;
 * `no`: not a binary. `libfoo.so.1.2` counts as `.so`.
 */
export function binaryClass(name: string, mime = ''): 'yes' | 'probe' | 'no' {
  const base = name.slice(Math.max(name.lastIndexOf('/'), name.lastIndexOf('\\')) + 1)
  const ext = extOf(base)
  if (KNOWN[ext] === true || /\.so(\.\d+)+$/i.test(base) || MIMES.test(mime)) return 'yes'
  if (PROBE[ext] === true) return 'probe'
  return ext === '' && base !== '' && !base.startsWith('.') ? 'probe' : 'no'
}
