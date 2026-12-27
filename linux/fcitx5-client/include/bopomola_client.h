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

/* Quick settings exposed in fcitx5's Configuration page (LINUX-W2-CLEAR-FCITX §3.2):
 * key_scheme: 0 Mac / 1 Microsoft / 2 Chewing; booleans: 0 off / 1 on. */
typedef struct BopomolaQuickSettings {
    uint32_t key_scheme;
    uint32_t prediction;
    uint32_t rerank;
    uint32_t candidate_vertical;
} BopomolaQuickSettings;

/* Flags returned by key, pick, tick and update (addon.rs). */
#define BOPOMOLA_EAT 1u   /* the key is the engine's: filterAndAccept */
#define BOPOMOLA_APPLY 2u /* *out is set: commit it, then show its preedit and candidates */
#define BOPOMOLA_CLEAR 4u /* drop the shown composition without committing (before *out, if there is one) */
#define BOPOMOLA_END 8u   /* the composition ends: commit the text it showed, then clear (before any new-connection *out; never with an owed *out) */
#define BOPOMOLA_POLL 16u /* keep (or start) the 30 ms poll timer and call bopomola_tick (also when the doorbell rings, bopomola_take_bell) */
#define BOPOMOLA_MODE 32u /* 中/英 changed: refresh the status area */
#define BOPOMOLA_REAP 64u       /* an engine was started: call bopomola_reap every 50 ms while it returns true */
#define BOPOMOLA_FULL_WIDTH 128u /* FullWidth state or status-area availability changed */
#define BOPOMOLA_SIMPLIFIED 256u /* SimplifiedOutput state changed */

BopomolaClient *bopomola_client_new(void);
void bopomola_client_free(BopomolaClient *client);
BopomolaCtx *bopomola_ctx_new(BopomolaClient *client);
void bopomola_ctx_free(BopomolaCtx *ctx);

/* sym: keysym; code: X keycode (evdev + 8); states: fcitx5 KeyStates; time: KeyEvent::time(), 0 when the frontend does not say; caps: fcitx5
 * CapabilityFlags; program: InputContext::program(). */
uint32_t bopomola_key(BopomolaClient *client, BopomolaCtx *ctx, uint32_t sym, uint32_t code, uint32_t states, bool release,
                      uint32_t time, uint64_t caps, const uint8_t *program, size_t program_len, BopomolaOut **out);
uint32_t bopomola_pick(BopomolaClient *client, BopomolaCtx *ctx, uint32_t index, uint64_t caps, const uint8_t *program,
                       size_t program_len, BopomolaOut **out);
uint32_t bopomola_tick(BopomolaClient *client, BopomolaCtx *ctx, BopomolaOut **out);
uint32_t bopomola_update(BopomolaClient *client, BopomolaCtx *ctx, uint64_t caps, const uint8_t *program, size_t program_len);
void bopomola_focus_in(BopomolaClient *client, BopomolaCtx *ctx, const uint8_t *program, size_t program_len);
/* Drops this context's active composition. Returns flags (BOPOMOLA_FULL_WIDTH / BOPOMOLA_SIMPLIFIED if state changed). */
uint32_t bopomola_release(BopomolaClient *client, BopomolaCtx *ctx);
bool bopomola_ascii(const BopomolaCtx *ctx);
/* What to show beside the composition while a word is marked and added, or nothing. Ask after every call above that takes `ctx`. A fixed text: it stays valid. */
void bopomola_hint(const BopomolaCtx *ctx, const uint8_t **ptr, size_t *len);
/* True iff KeyScheme == 2 (Chewing) and Layout <= 1 (Standard/ETen): only then is FullWidth shown. */
bool bopomola_full_width_enabled(const BopomolaClient *client);
/* Current full-width state of this input context (always false when disconnected or FullWidth disabled). */
bool bopomola_full_width(const BopomolaClient *client, const BopomolaCtx *ctx);
/* Toggle full-width for this context (from fcitx5 StatusArea Action::activate).
 * Returns flags to pass to apply() (may include BOPOMOLA_CLEAR, BOPOMOLA_REAP, BOPOMOLA_FULL_WIDTH). */
uint32_t bopomola_toggle_full_width(BopomolaClient *client, BopomolaCtx *ctx, uint64_t caps,
                                    const uint8_t *program, size_t program_len);
/* Current SimplifiedOutput state (initialized from settings.conf, synced with engine and panel toggles). */
bool bopomola_simplified_output(const BopomolaClient *client);
/* Toggle SimplifiedOutput (from fcitx5 StatusArea SimplifiedAction::activate).
 * Persists asynchronously to settings.conf; fail-closed on CAP_PASSWORD / password managers.
 * Returns flags to pass to apply() (may include BOPOMOLA_CLEAR, BOPOMOLA_SIMPLIFIED). */
uint32_t bopomola_toggle_simplified_output(BopomolaClient *client, BopomolaCtx *ctx, uint64_t caps,
                                           const uint8_t *program, size_t program_len);
bool bopomola_reap(BopomolaClient *client);
/* The engine's doorbell: a socket that gets a zero byte each time a background job of this client finished, so bopomola_tick can
 * be called at once instead of at the poll timer's next turn. Ask after every call that may have connected; each connection gives
 * it once, -1 otherwise (also from an engine that has none). The caller owns the descriptor and closes it; the client never
 * touches it again. End of file: that connection is gone. Never write to it. */
int bopomola_take_bell(BopomolaClient *client);
/* The quick settings in use: those of settings.conf, or the last ones read while it is refused. false: nothing in *out (no client). */
bool bopomola_settings_read(BopomolaClient *client, BopomolaQuickSettings *out);
bool bopomola_settings_apply_async(BopomolaClient *client, const BopomolaQuickSettings *prev,
                                   const BopomolaQuickSettings *next);

void bopomola_out_free(BopomolaOut *out);
void bopomola_out_commit(const BopomolaOut *out, const uint8_t **ptr, size_t *len);
void bopomola_out_preedit(const BopomolaOut *out, const uint8_t **ptr, size_t *len);
size_t bopomola_out_cursor(const BopomolaOut *out); /* byte offset into the preedit */
/* What the user marked to add it: bytes `*from` to `*to` of the preedit. false: nothing is marked, and neither is written. */
bool bopomola_out_mark(const BopomolaOut *out, size_t *from, size_t *to);
size_t bopomola_out_candidate_count(const BopomolaOut *out);
bool bopomola_out_candidate(const BopomolaOut *out, size_t index, const uint8_t **ptr, size_t *len);
/* What to draw in front of candidate `index`: the key that picks it, the Tab glyph on the passive prediction row, or nothing. */
void bopomola_out_candidate_label(const BopomolaOut *out, size_t index, const uint8_t **ptr, size_t *len);
int32_t bopomola_out_selected(const BopomolaOut *out); /* -1: the passive prediction row (or no list) */
bool bopomola_out_vertical(const BopomolaOut *out);

#ifdef __cplusplus
}
#endif

#endif
