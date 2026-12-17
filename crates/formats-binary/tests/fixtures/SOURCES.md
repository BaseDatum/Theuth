# Fixtures

Every binary here is built by us from the sources in this directory (`demo.c`, `main.c`, `wasm.c`, `ver.rc`,
`ent.plist`; AGPL-3.0-or-later, part of theuth) with `make-fixtures.sh`. No third-party executables.

| file | how |
|---|---|
| `demo-x64.o` | ELF x86-64 relocatable: Homebrew clang `-target x86_64-linux-gnu -O1 -c demo.c` |
| `libdemo-x64.so` | ELF x86-64 shared object: `demo-x64.o` linked by rust-lld `-flavor gnu -shared --build-id=sha1` |
| `libdemo-a64.so` | ELF AArch64 shared object: clang `-target aarch64-linux-gnu`, rust-lld |
| `demo-thumb.o` | ELF ARMv7 Thumb-2 relocatable: clang `-target armv7a-linux-gnueabihf -mthumb` |
| `demo-fat` | Mach-O universal (arm64 + x86_64) executable from `main.c demo.c`, ad-hoc signed with `ent.plist` entitlements and identifier `com.theuth.fixture.demo` |
| `libdemo.dylib` | Mach-O arm64 dylib, install name `@rpath/libdemo.dylib` |
| `demo.exe` | PE32+ console exe: `x86_64-w64-mingw32-gcc -O1 -s main.c demo.c` plus the `ver.rc` version resource (windres) |
| `demo.dll` | PE32+ DLL exporting `classify`, `greet`, `demo_main`: `x86_64-w64-mingw32-gcc -O1 -s -shared demo.c` |
| `demo.wasm` | wasm32 module from `wasm.c` (clang `-target wasm32 -nostdlib`, rust-lld `-flavor wasm --no-entry --export=classify --allow-undefined`), imports `env.log_i32` |
| `hello.com` | 25-byte DOS .COM, hand-assembled: `mov ah,9; mov dx,0x10d; int 21h; mov ax,4c00h; int 21h; nop; "Hello, COM!$"` |
