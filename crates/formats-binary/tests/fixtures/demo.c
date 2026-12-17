/* Tiny licence-clean fixture source (AGPL-3.0-or-later, part of theuth). */
static const char banner[] = "theuth binary fixture v1";
__attribute__((noinline)) int classify(int x) {
    if (x < 0) return -1;
    if (x == 0) return 0;
    int acc = 0;
    for (int i = 0; i < x; i++) acc += i & 3;
    return acc > 10 ? 2 : 1;
}
__attribute__((noinline)) const char *greet(void) { return banner; }
int demo_main(int argc) { return classify(argc) + (greet()[0] == 't'); }
