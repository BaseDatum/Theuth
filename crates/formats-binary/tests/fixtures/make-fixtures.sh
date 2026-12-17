#!/bin/sh
# Rebuild the binary fixtures (macOS host: Homebrew llvm, mingw-w64, Xcode cc/codesign, a rustup toolchain's rust-lld).
set -e
cd "$(dirname "$0")"
TC=$(ls -d ~/.rustup/toolchains/*-aarch64-apple-darwin | tail -1)
LLD="env DYLD_LIBRARY_PATH=$TC/lib $TC/lib/rustlib/aarch64-apple-darwin/bin/rust-lld"
C=/opt/homebrew/opt/llvm/bin/clang
$C -target x86_64-linux-gnu -O1 -fno-asynchronous-unwind-tables -c demo.c -o demo-x64.o
$LLD -flavor gnu -shared -soname libdemo.so.1 -o libdemo-x64.so demo-x64.o --build-id=sha1
$C -target aarch64-linux-gnu -O1 -fno-asynchronous-unwind-tables -c demo.c -o demo-a64.o
$LLD -flavor gnu -shared -soname libdemo.so.1 -o libdemo-a64.so demo-a64.o
rm demo-a64.o
$C -target armv7a-linux-gnueabihf -mthumb -O1 -c demo.c -o demo-thumb.o
cc -O1 -arch arm64 -arch x86_64 -o demo-fat main.c demo.c -mmacosx-version-min=11.0
codesign -s - -f --identifier com.theuth.fixture.demo --entitlements ent.plist demo-fat
cc -O1 -arch arm64 -dynamiclib -install_name @rpath/libdemo.dylib -o libdemo.dylib demo.c -mmacosx-version-min=11.0
x86_64-w64-mingw32-windres ver.rc -O coff -o ver.o
x86_64-w64-mingw32-gcc -O1 -s -o demo.exe main.c demo.c ver.o
rm ver.o
x86_64-w64-mingw32-gcc -O1 -s -shared -o demo.dll demo.c
$C -target wasm32 -O1 -nostdlib -c wasm.c -o wasm.o
$LLD -flavor wasm --no-entry --export=classify --allow-undefined -o demo.wasm wasm.o
rm wasm.o
printf '\264\011\272\015\001\315\041\270\000\114\315\041\220Hello, COM!$' > hello.com
