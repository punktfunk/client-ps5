/* Link-only stub for libSceMouse: the names the client imports, no code. The console's module
 * provides the bodies; the SDK ships no stub for it. */
#define STUB(name) __asm__(".global " #name "\n.type " #name " @function\n" #name ":\n")
STUB(sceMouseInit);
STUB(sceMouseOpen);
STUB(sceMouseRead);
STUB(sceMouseClose);
