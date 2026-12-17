/* Tiny licence-clean fixture source (AGPL-3.0-or-later, part of theuth). */
__attribute__((import_module("env"), import_name("log_i32"))) void log_i32(int);
#include "demo.c"
__attribute__((export_name("run"))) int run(int x) { log_i32(x); return demo_main(x); }
