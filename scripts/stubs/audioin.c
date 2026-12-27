/* Link-only stub for libSceAudioIn: the names the probe imports, no code. The console's module
 * provides the bodies; the SDK ships no stub for it. */
#define STUB(name) __asm__(".global " #name "\n.type " #name " @function\n" #name ":\n")
STUB(sceAudioInInit);
STUB(sceAudioInOpen);
STUB(sceAudioInInput);
STUB(sceAudioInGetSilentState);
STUB(sceAudioInClose);
