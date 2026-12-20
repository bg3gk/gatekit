#ifndef GATEKIT_TADPOLE_H
#define GATEKIT_TADPOLE_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
typedef struct TadpoleSession TadpoleSession;
typedef struct TadpoleBuffer { uint8_t *data; size_t len; } TadpoleBuffer;
uint32_t tadpole_abi_version(void);
TadpoleSession *tadpole_session_new(void);
/* One UTF-8 JSON request, no terminating NUL required. Reply buffer is not NUL terminated.
 * Calls on one session serialize. Keep the session alive until all requests return.
 * Native debugger jobs may be started/polled/cancelled through the same JSON API.
 */
TadpoleBuffer tadpole_request(TadpoleSession *, const uint8_t *data, size_t len);
void tadpole_buffer_free(TadpoleBuffer);
/* Joins workers; can wait for native cleanup. Must not race with another request/free. */
void tadpole_session_free(TadpoleSession *);
/* DBI builds retain Frida's global runtime for process lifetime: do not FreeLibrary
 * a DBI-enabled Tadpole DLL before process exit. Native-only builds have no such runtime.
 */
#ifdef __cplusplus
}
#endif
#endif
