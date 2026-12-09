/* The C ABI of bopomola-fcitx5-client (LINUX-C5 §2.2 item 1; docs/spec/linux.md §7), the Rust static library the fcitx5
 * addon links. Rust owns every handle: free each only with its own _free (NULL is fine). Strings an Out lends are UTF-8, not
 * NUL-terminated, valid until that Out is freed. Call everything from the thread that made the client (fcitx5's main
 * thread); another thread gets the pass-through answer. No function blocks longer than 500 ms. */
#ifndef BOPOMOLA_CLIENT_H
#define BOPOMOLA_CLIENT_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct BopomolaClient BopomolaClient;
typedef struct BopomolaCtx BopomolaCtx;
typedef struct BopomolaOut BopomolaOut;

/* Flags returned by key, pick, tick and update (addon.rs). */
#define BOPOMOLA_EAT 1u   /* the key is the engine's: filterAndAccept */
#define BOPOMOLA_APPLY 2u /* *out is set: commit it, then show its preedit and candidates */
#define BOPOMOLA_CLEAR 4u /* drop the shown composition without committing */
#define BOPOMOLA_END 8u   /* the composition ends: commit the text it showed, then clear (never set together with *out) */
#define BOPOMOLA_POLL 16u /* keep (or start) the 30 ms poll timer and call bopomola_tick */
#define BOPOMOLA_MODE 32u /* 中/英 changed: refresh the status area */
#define BOPOMOLA_REAP 64u /* an engine was started: call bopomola_reap every 50 ms while it returns true */

BopomolaClient *bopomola_client_new(void);
void bopomola_client_free(BopomolaClient *client);
BopomolaCtx *bopomola_ctx_new(BopomolaClient *client);
void bopomola_ctx_free(BopomolaCtx *ctx);

/* sym: keysym; code: X keycode (evdev + 8); states: fcitx5 KeyStates; caps: fcitx5 CapabilityFlags; program: InputContext::program(). */
uint32_t bopomola_key(BopomolaClient *client, BopomolaCtx *ctx, uint32_t sym, uint32_t code, uint32_t states, bool release,
                      uint64_t caps, const uint8_t *program, size_t program_len, BopomolaOut **out);
uint32_t bopomola_pick(BopomolaClient *client, BopomolaCtx *ctx, uint32_t index, uint64_t caps, const uint8_t *program,
                       size_t program_len, BopomolaOut **out);
uint32_t bopomola_tick(BopomolaClient *client, BopomolaCtx *ctx, BopomolaOut **out);
uint32_t bopomola_update(BopomolaClient *client, BopomolaCtx *ctx, uint64_t caps, const uint8_t *program, size_t program_len);
void bopomola_focus_in(BopomolaClient *client, BopomolaCtx *ctx, const uint8_t *program, size_t program_len);
void bopomola_release(BopomolaClient *client, BopomolaCtx *ctx);
bool bopomola_ascii(const BopomolaCtx *ctx);
bool bopomola_reap(BopomolaClient *client);

void bopomola_out_free(BopomolaOut *out);
void bopomola_out_commit(const BopomolaOut *out, const uint8_t **ptr, size_t *len);
void bopomola_out_preedit(const BopomolaOut *out, const uint8_t **ptr, size_t *len);
size_t bopomola_out_cursor(const BopomolaOut *out); /* byte offset into the preedit */
size_t bopomola_out_candidate_count(const BopomolaOut *out);
bool bopomola_out_candidate(const BopomolaOut *out, size_t index, const uint8_t **ptr, size_t *len);
int32_t bopomola_out_selected(const BopomolaOut *out); /* -1: the passive prediction row (or no list) */
bool bopomola_out_vertical(const BopomolaOut *out);

#ifdef __cplusplus
}
#endif

#endif
