#pragma once
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Return value of sj_settings_preflight_and_headless() meaning:
// preflight passed, no headless CLI action was requested, single-instance GUI mutex is held,
// proceed to launch the WinUI 3 window.
// Any non-negative return value (0, 2, 3, 4) is the process exit code to return immediately.
#define SJ_SETTINGS_LAUNCH_GUI (-1)

// Initial GUI launch actions returned by sj_settings_initial_action().
#define SJ_SETTINGS_ACTION_NONE 0
#define SJ_SETTINGS_ACTION_UPDATE_NOW 1

// Runs panic-hook install, token self_check_ok, closed-world CLI parsing, DLL directory hardening,
// and single-instance mutex/activation.
// - Headless modes (--check-update, --open-update, --clear-learning, --toast-activated [-Embedding]) execute completely here and return 0.
// - GUI modes (no args, --update-now): if an existing GUI instance is running, activates it (for --update-now,
//   polls up to 2,000 ms for the verified HWND and confirms PostMessageW of the build-identity-scoped update-now
//   message, returning 0 on confirmed handoff or 3 on handoff timeout/failure); otherwise returns SJ_SETTINGS_LAUNCH_GUI (-1).
// - Unknown CLI args -> 4; token self-check fail -> 2; DLL dir setup or --update-now handoff fail -> 3.
int32_t sj_settings_preflight_and_headless(void);

// Frees any heap-allocated UTF-8 string returned by sj_settings_*_json / out strings. Safe on NULL.
void sj_settings_free_str(char* ptr);

// Static metadata (all UTF-8, NUL-terminated, valid for process lifetime; do NOT free).
int32_t sj_settings_is_release_ids(void);
const char* sj_settings_product_name(void);
const char* sj_settings_window_title(void);
const char* sj_settings_app_version(void);

// Full initial state snapshot as UTF-8 JSON (caller must free with sj_settings_free_str):
// {
//   "settings": {
//     "key_scheme": 0|1, "layout": 0|1|2|3, "punct_layout": 0|1|3,
//     "shift_punct": 0|1, "ctrl_punct_mode": 0|1|2, "backtick_key": 0|1|2|3, "shift_letter": 0|1|2,  // 0 follows key_scheme; the choice, from the newer or the older stored values (sj_settings_marks_reachable 0: backtick_key acts as 0)
//     "space_behavior": 0|1|2, "shift_enter_commit_only": bool,
//     "user_word_marking": 0|1|2,  // 0 follows key_scheme (on for 1), 1 on, 2 off
//     "half_punct": bool, "half_punct_mask": u32, "half_punct_default_mask": u32,
//     "profile_mode": 0|1|2,
//     "app_profiles": [ {"name": "...", "mode": 0|1}, ... ],
//     "candidate_forward": bool, "selection_keys": 0|1,  // 0 the digits pick, 1 asdfghjkl too
//     "prediction": bool, "browser_first_syllable": bool, "abbreviation": bool,
//     "english": bool, "english_reversal_guard": bool, "english_key_order": bool, "english_overwrite": bool, "english_raw_preedit": bool, "english_lower_first": bool,
//     "shift_toggle": bool, "shift_side": 0|1|2,
//     "cjk_spacing": bool, "simplified_output": bool,
//     "demote_sensitive": bool, "rerank": bool, "rerank_level": 0|1|2,
//     "pack_acg": bool, "pack_quotes": bool, "pack_it": bool, "pack_meme": bool, "pack_beauty": bool,
//     "pack_medical": bool, "pack_legal": bool, "pack_astro": bool, "pack_acgmeme": bool,
//     "fuzzy_flags": u32, "tone3_sandhi": bool,
//     "candidate_vertical": bool, "candidate_size": 0|1|2,
//     "diag_log": bool,
//     "shuangpin_scheme": 0|1|2,              // 0 Microsoft (default), 1 GB/T 34947-2017, 2 custom
//     "shuangpin_custom_installed": bool,     // a stored custom file the host would accept
//     "shuangpin_custom_name": "..." | null,  // sanitized basename, only when installed
//     "asset_mode": 0|1                       // 0 memory first (default), 1 speed first
//   },
//   "update": {
//     "auto_check": bool, "notify": bool,
//     "check_interval_secs": 3600|21600|86400|259200|604800|2592000,
//     "status": "never"|"up_to_date"|"available"|"error",
//     "available_version": [major, minor, patch] | null,
//     "status_text": "..."
//   },
//   "host": {
//     "connected": bool,
//     "learning_status_flags": u32,
//     "memory_status_text": "...",
//     "rerank_levels_mask": u32,
//     "rerank_level_enabled_by_host": bool,
//     "diag_empty": bool
//   },
//   "acg_date": "YYYY-MM-DD" | null,
//   "win_shift_hotkey_mode": "none"|"alt_shift"|"ctrl_shift"|"both",
//   "models": [ {"code": "...", "role": "...", "file": "...", "sha256_short": "..."}, ... ],
//   "running_apps": [ "app.exe", ... ],
//   "half_punct_items": [ {"bit": u8, "label": "...", "group": 0|1|2}, ... ]
// }
char* sj_settings_load_state_json(void);

// Refreshes external live state (host pipe config + diag_empty + update HKCU state + running_apps).
// Returns JSON with keys: "host", "update", "running_apps". Caller frees with sj_settings_free_str.
char* sj_settings_refresh_external_json(void);

// Refreshes only running same-user visible apps: returns JSON array ["a.exe", ...]. Caller frees.
char* sj_settings_enum_running_apps_json(void);

// Immediate HKCU writes (allowlisted VAL_* keys only, anti-symlink reg.rs).
// Returns 1 on success, 0 on failure/rejected key.
int32_t sj_settings_write_dword(const char* val_name_utf8, uint32_t value);

// The two choices that also keep the value an earlier version reads: CtrlPunctMode (0 follow, 1 on, 2 off) with CtrlPunct, and BacktickKey (0 follow, 1 the
// middle dot, 2 the leader, 3 the symbol menu) with SymbolMenu. Return 1 when both values were written, 0 on failure or a value out of range.
int32_t sj_settings_write_ctrl_punct_mode(uint32_t choice);
int32_t sj_settings_write_backtick_key(uint32_t choice, uint32_t key_scheme);

// 1 when the everyday full-width marks can all be typed with these settings (docs/spec/keys-and-composition.md 4.1.5), else 0: the page then refuses the choice.
int32_t sj_settings_marks_reachable(uint32_t key_scheme, uint32_t layout, uint32_t ctrl_punct_mode, uint32_t backtick_key);

// Writes UpdateAutoCheck (is_notify == 0) or UpdateNotify (is_notify != 0) under HKCU\...\Update.
// Returns 1 on success, 0 on failure.
int32_t sj_settings_write_update_flag(int32_t is_notify, int32_t enabled);

// Writes UpdateCheckInterval (REG_DWORD) under HKCU\...\Update (anti-symlink).
// Strictly rejects any value outside the 6 closed presets {3600, 21600, 86400, 259200, 604800, 2592000}.
// Returns 1 on success, 0 on failure or rejected value.
int32_t sj_settings_write_update_check_interval(uint32_t secs);

// Starts the in-app signed update flow on a background worker thread (manifest verification ->
// hardened per-hop WinHTTP download -> 3-layer pinned staging -> triple-gate SHA-256 + WinVerifyTrust +
// leaf-cert SHA-256/EKU verification -> CreateProcessW launch).
// Enforces unpackaged Medium self_check and release-ids && !timing (or update-test).
// Returns 1 if started, 0 if refused or already active.
int32_t sj_settings_start_in_app_update(void);

// Polls the current in-app update state snapshot as UTF-8 JSON (caller frees with sj_settings_free_str):
// {"phase":"idle"|"checking"|"downloading"|"verifying"|"launching"|"launched"|"cancelled"|"error",
//  "bytes_done":u64,"bytes_total":u64,"version":[M,m,p]|null,"error_text":"..."|null}
// Returns NULL on self_check failure.
char* sj_settings_poll_in_app_update(void);

// Signals cancellation of an in-progress in-app update and waits briefly so the worker deletes
// any partial staged file via handle-based mark_delete. Returns 1 on success, 0 on self_check failure.
int32_t sj_settings_cancel_in_app_update(void);

// Consumes and returns the initial GUI launch action (SJ_SETTINGS_ACTION_NONE or SJ_SETTINGS_ACTION_UPDATE_NOW).
int32_t sj_settings_initial_action(void);

// Returns the build-identity-scoped RegisterWindowMessageW ID used to wake an already-open settings
// window into the About page in-app update flow (zero payload), or 0 on error.
uint32_t sj_settings_update_now_msg(void);

// Validates, checks 256 cap, and writes HKCU\...\AppProfiles\<sanitized_name> = mode (0=chat, 1=formal).
// Returns 1 on success (sets *out_sanitized_utf8 to sanitized name if non-NULL),
// or 0 on error (sets *out_err_utf8 to zh-TW user-facing error message if non-NULL).
// Caller frees non-NULL out strings with sj_settings_free_str.
int32_t sj_settings_upsert_app_profile(
    const char* raw_name_utf8,
    uint32_t mode,
    char** out_sanitized_utf8,
    char** out_err_utf8);

// Deletes an entry from HKCU\...\AppProfiles. Returns 1 on success, 0 on failure.
int32_t sj_settings_delete_app_profile(const char* name_utf8);

// Clears learning memory via pipe (if host running) or offline clear (ONLY if HostNotRunning).
// Returns 1 on success, 0 on failure.
int32_t sj_settings_clear_learning(void);

// What the confirmation of 清除選字記憶 says (static UTF-8, do NOT free); the taskbar menu's own confirmation says the same.
const char* sj_settings_clear_learning_question(void);

// Fetches diagnostic snapshot from host pipe for preview modal.
// Returns JSON: {"ok": bool, "empty": bool, "clear_gen": u64, "text": "..."} (CRLF normalized).
// Caller frees with sj_settings_free_str.
char* sj_settings_get_diag_preview_json(void);

// Copies diagnostic text to clipboard ONLY IF pipe recheck confirms clear_gen matches preview_clear_gen,
// attaching all 3 Windows clipboard privacy exclusion formats.
// Returns 1 = Copied, 0 = Aborted (cleared/changed), -1 = Failed.
int32_t sj_settings_copy_diag_checked(intptr_t hwnd, uint64_t preview_clear_gen, const char* text_utf8);

// Blocking network update check (call from a background thread, NOT the UI thread!).
// Returns JSON matching the "update" object shape above. Caller frees with sj_settings_free_str.
char* sj_settings_check_update_now_json(void);

// Opens https://github.com/Nanako0129/BopoMola/releases/tag/v{M}.{m}.{p} in the default browser.
// Returns 1 on success, 0 on failure.
int32_t sj_settings_open_download_page(intptr_t hwnd, uint32_t major, uint32_t minor, uint32_t patch);

// Opens https://bopomola.dev/ in the default browser. Returns 1 on success, 0 on failure.
int32_t sj_settings_open_website(intptr_t hwnd);

// SHUANGPIN-SCHEME-2: imports a custom Double Pinyin scheme (JSON, INI, or YAML, at most 64 KiB)
// from a local drive path (NUL-terminated UTF-16). Out-pointers are cleared first. Returns 1 on success and sets *out_name_utf8 to the
// sanitized basename (possibly empty); returns 0 on failure and sets *out_err_utf8 to a fixed zh-TW message (never a path or file
// content). The stored scheme becomes active (ShuangpinScheme = 2). Caller frees non-NULL out strings with sj_settings_free_str.
int32_t sj_settings_import_shuangpin_file(const uint16_t* path_utf16, char** out_name_utf8, char** out_err_utf8);

// SHUANGPIN-SCHEME-2: back to Microsoft Double Pinyin; deletes the stored custom file and clears its name (the generation is kept).
// Returns a bit set: SJ_SHUANGPIN_RESET_REGISTRY (the registry now selects Microsoft) | SJ_SHUANGPIN_RESET_FILES (the files are gone).
#define SJ_SHUANGPIN_RESET_REGISTRY 1
#define SJ_SHUANGPIN_RESET_FILES 2
int32_t sj_settings_reset_shuangpin_scheme(void);

// ---- 自訂詞 (docs/spec/user-words.md §6): the count on the page 選字記憶 and the page with the list ----
//
// SjUserWords holds everything there is to know about them; the window draws it. It belongs to the UI thread and never waits. After every call that may
// have changed something: take the job, if there is one, and run it on another thread; then draw the state again. All functions take NULL.
typedef struct SjUserWords SjUserWords;
typedef struct SjUserWordsJob SjUserWordsJob;
typedef struct SjUserWordsReply SjUserWordsReply;

// Freeing it zeroes every word in it.
SjUserWords* sj_user_words_new(void);
void sj_user_words_free(SjUserWords* h);

// The page 選字記憶 is shown, or the window came to the front with it: asks how many words there are.
void sj_user_words_count(SjUserWords* h);
// The page with the list is shown.
void sj_user_words_open(SjUserWords* h);
// The window came to the front with that page: reads the list again if it is another one now.
void sj_user_words_foreground(SjUserWords* h);
// The user wants to leave that page (or to close the window). 1: it is left, and nothing of it is kept. 0: something is still to be done or answered. Then
// SJ_USER_WORDS_OPEN goes away by itself when all of it has worked; if something has not, the page stays, says so, and the wish is over
// (SJ_USER_WORDS_CAN_CHANGE is back with SJ_USER_WORDS_OPEN). That takes seconds at most.
int32_t sj_user_words_leave(SjUserWords* h);

void sj_user_words_search(SjUserWords* h, const uint16_t* text, uint32_t len);
// A pointer went down anywhere in the window, whatever page it shows (µs and place of the pointer event, always in the same coordinates), and Space or Enter
// went down on the button of a row (`repeat`: it is held down). They tell a click of its own from the second half of a double click, or of a key that is held.
void sj_user_words_pointer_down(SjUserWords* h, uint64_t at_us, double x, double y);
void sj_user_words_key_down(SjUserWords* h, uint64_t row, int32_t repeat);
// A pointer or a key went up anywhere in the window, after the button under it has had it. A click that comes much later is of no press: a screen reader's.
void sj_user_words_press_ended(SjUserWords* h);
// The button of a row was clicked. 1: its word is going to be removed.
int32_t sj_user_words_remove(SjUserWords* h, uint64_t row);
// The button of a notice was clicked (sj_user_words_notice_button). What it does may have to be confirmed first: SJ_USER_WORDS_TEXT_CONFIRM_TITLE.
void sj_user_words_press(SjUserWords* h, uint32_t button);
// 清除自訂詞… was clicked; it is always confirmed first.
void sj_user_words_clear(SjUserWords* h);
// The answer to the confirmation. Nothing happens when there is none, or none any more.
void sj_user_words_answer(SjUserWords* h, int32_t yes);

// 加入 was clicked with these two in the boxes; what came of it is SJ_USER_WORDS_TEXT_MESSAGE.
void sj_user_words_add(SjUserWords* h, const uint16_t* word, uint32_t word_len, const uint16_t* reading, uint32_t reading_len);
// 1, once, after that word was added: the boxes can be cleared.
int32_t sj_user_words_take_added(SjUserWords* h);

// A file of words was picked, by its whole path (ends with a NUL). 1: it is going to be looked at, and its dialog can be shown. Nothing is added before
// sj_user_words_import_confirm.
int32_t sj_user_words_import_file(SjUserWords* h, const uint16_t* path);
// How it is to be read was chosen; it is looked at again.
#define SJ_IMPORT_FORMAT_AUTO 0u
#define SJ_IMPORT_FORMAT_TSV 1u
#define SJ_IMPORT_FORMAT_CSV 2u
#define SJ_IMPORT_COLS_AUTO 0u
#define SJ_IMPORT_COLS_READING_WORD 1u
#define SJ_IMPORT_COLS_WORD_READING 2u
void sj_user_words_import_how(SjUserWords* h, uint32_t format, uint32_t col_order);
// 確認匯入 was clicked. 1: the words are going to be added, and the dialog is over.
int32_t sj_user_words_import_confirm(SjUserWords* h);
// The dialog was closed in any other way. What was read of the file is zeroed.
void sj_user_words_import_cancel(SjUserWords* h);
#define SJ_IMPORT_OPEN 1u         // there is a file, and its dialog is shown
#define SJ_IMPORT_LOOKING 2u      // it is being looked at
#define SJ_IMPORT_HAS_FILE 4u     // it could be read, so how can be chosen
#define SJ_IMPORT_CAN_CONFIRM 8u  // it has new words, and there is room for them
uint32_t sj_user_words_import_state(SjUserWords* h);

// The job to run now, once; NULL when there is none.
SjUserWordsJob* sj_user_words_take_job(SjUserWords* h);
// Runs a job, which takes seconds at most, and frees it. Any thread.
SjUserWordsReply* sj_user_words_run(SjUserWordsJob* job);
// The reply of a job that could not be run, and frees the job.
SjUserWordsReply* sj_user_words_give_up(SjUserWordsJob* job);
// Takes the reply (one that came too late is dropped) and frees it, also when `h` is NULL.
void sj_user_words_take(SjUserWords* h, SjUserWordsReply* reply);
// Zeroes and frees a reply that nobody can take. Any thread.
void sj_user_words_reply_free(SjUserWordsReply* reply);

#define SJ_USER_WORDS_OPEN 1u        // the page with the list is shown
#define SJ_USER_WORDS_LIST 2u        // it has a list and a search, or will have them
#define SJ_USER_WORDS_CAN_CHANGE 4u  // the buttons of the notices can be clicked
#define SJ_USER_WORDS_CAN_CLEAR 8u   // 清除自訂詞… can be clicked
#define SJ_USER_WORDS_LEAVING 16u        // sj_user_words_leave gave 0, and what it waits for is not over
#define SJ_USER_WORDS_CAN_ADD 32u        // 加入 and 匯入… can be clicked
#define SJ_USER_WORDS_MESSAGE_ERROR 64u  // SJ_USER_WORDS_TEXT_MESSAGE reports an error or uncertain outcome
uint32_t sj_user_words_state(SjUserWords* h);

#define SJ_USER_WORDS_TEXT_SUMMARY 0u        // beside the name on the page 選字記憶
#define SJ_USER_WORDS_TEXT_PLACEHOLDER 1u    // in place of the rows; NULL when there are rows
#define SJ_USER_WORDS_TEXT_MESSAGE 2u        // what came of the last change
#define SJ_USER_WORDS_TEXT_NOTICE 3u         // `of`: its index, from the top; NULL after the last one
#define SJ_USER_WORDS_TEXT_NOTICE_BUTTON 4u  // `of`: the same index; NULL without a button
#define SJ_USER_WORDS_TEXT_WORD 5u           // `of`: the row
#define SJ_USER_WORDS_TEXT_READING 6u        // `of`: the row
#define SJ_USER_WORDS_TEXT_CONFIRM_TITLE 7u  // NULL when nothing is to be confirmed
#define SJ_USER_WORDS_TEXT_CONFIRM_BODY 8u
#define SJ_USER_WORDS_TEXT_CONFIRM_BUTTON 9u
#define SJ_USER_WORDS_TEXT_IMPORT_SUMMARY 10u  // the numbers of the file, or why there are none; NULL without a file
#define SJ_USER_WORDS_TEXT_IMPORT_NOTE 11u     // why it cannot be added, when it could be read
#define SJ_USER_WORDS_TEXT_IMPORT_ROW 12u      // `of`: the index of a row that is not taken; NULL after the last one that is named
#define SJ_USER_WORDS_TEXT_IMPORT_MORE 13u     // that there are more of them
// UTF-16, `*len` units and no NUL; NULL when there is no such text. Valid until the next call with `h`: copy it at once, and only into what is shown.
const uint16_t* sj_user_words_text(SjUserWords* h, uint32_t which, uint64_t of, uint32_t* len);

// For sj_user_words_press; 0 when that notice has no button.
uint32_t sj_user_words_notice_button(SjUserWords* h, uint32_t index);

#define SJ_USER_WORDS_ROW_CAN_REMOVE 1u
#define SJ_USER_WORDS_ROW_UNFINISHED 2u  // an earlier removal was not finished
uint32_t sj_user_words_row(SjUserWords* h, uint64_t row);

// The steps from the rows as the last call left them to the rows as they are now, to be made in this order. A row is the number of a word: it stays the
// same from list to list, and no other word ever gets it.
#define SJ_USER_WORDS_EDIT_CLEAR 0u   // all rows go
#define SJ_USER_WORDS_EDIT_REMOVE 1u  // the one at `at` goes
#define SJ_USER_WORDS_EDIT_INSERT 2u  // `row` comes at `at`
typedef struct SjUserWordsEdit {
    uint32_t what;
    uint32_t at;
    uint64_t row;
} SjUserWordsEdit;
// Valid until the next call of this function.
const SjUserWordsEdit* sj_user_words_edits(SjUserWords* h, uint32_t* count);

// Where the keyboard should go now that a removal took the button it was on, once: 0 nowhere, 1 to the button of `*row`, 2 to the search.
uint32_t sj_user_words_take_focus(SjUserWords* h, uint64_t* row);

// ---- 詞彙排序查詢 (docs/spec/windows-tip.md §7): how the words of a reading are ranked, and why ----
//
// Read-only. SjInspect belongs to the UI thread and never waits: as with SjUserWords, take the job after sj_inspect_ask, run it on another thread, and give
// the reply back. All functions take NULL.
typedef struct SjInspect SjInspect;
typedef struct SjInspectJob SjInspectJob;
typedef struct SjInspectReply SjInspectReply;

// Freeing it zeroes every word in it.
SjInspect* sj_inspect_new(void);
void sj_inspect_free(SjInspect* h);

// 查詢 was clicked. `query`: a word or a reading. `left`: the text before it, or nothing. An earlier question is given up.
void sj_inspect_ask(SjInspect* h, const uint16_t* query, uint32_t query_len, const uint16_t* left, uint32_t left_len);
// The page is left: nothing of it is kept, and 注音鍵 is off again.
void sj_inspect_clear(SjInspect* h);
// 注音鍵, off at first: while it is on, the keys type a reading into the box of the question (sj_reading_key).
void sj_inspect_set_reading_keys(SjInspect* h, int32_t on);
int32_t sj_inspect_reading_keys(SjInspect* h);

// As sj_user_words_take_job, _run, _give_up, _take and _reply_free. sj_inspect_take gives 1 when it was the reply to the last question; any other is
// dropped, and what is shown stays as it is.
SjInspectJob* sj_inspect_take_job(SjInspect* h);
SjInspectReply* sj_inspect_run(SjInspectJob* job);
SjInspectReply* sj_inspect_give_up(SjInspectJob* job);
int32_t sj_inspect_take(SjInspect* h, SjInspectReply* reply);
void sj_inspect_reply_free(SjInspectReply* reply);

// 1 while an answer is awaited.
int32_t sj_inspect_is_asking(SjInspect* h);
// The readings that were found, and the words of one of them, the first one ranked highest.
uint32_t sj_inspect_groups(SjInspect* h);
uint32_t sj_inspect_rows(SjInspect* h, uint32_t group);

#define SJ_INSPECT_TEXT_MESSAGE 0u  // in place of the words
#define SJ_INSPECT_TEXT_NOTICE 1u   // `index`: from the top; NULL after the last one
#define SJ_INSPECT_TEXT_READING 2u  // `group`
#define SJ_INSPECT_TEXT_RANK 3u     // `group`, `row`; so are the next ones
#define SJ_INSPECT_TEXT_WORD 4u
#define SJ_INSPECT_TEXT_SOURCE 5u
#define SJ_INSPECT_TEXT_BADGE 6u    // `index`: a rule that had a part in the place; NULL after the last one
#define SJ_INSPECT_TEXT_DETAIL 7u   // the scores, how strong the memory is, and the day of the last use
// As sj_user_words_text.
const uint16_t* sj_inspect_text(SjInspect* h, uint32_t which, uint32_t group, uint32_t row, uint32_t index, uint32_t* len);

// ---- fields for readings (docs/spec/windows-tip.md §7): 注音 on the page 自訂詞, and 查詢詞或注音 with 注音鍵 on ----

// The keyboard layout as it is stored now, when its keys can type a reading without the input method (0 標準, 1 倚天); -1 for the others.
int32_t sj_reading_keys_layout(void);
#define SJ_READING_KEY_PASS (-1)
#define SJ_READING_KEY_SHIFT 1u
#define SJ_READING_KEY_OTHER 2u  // Ctrl, Alt or the Windows key
// What the key `vk` does to such a field. `layout`: from sj_reading_keys_layout. `mods`: SJ_READING_KEY_* that are down with it. `before`: the UTF-16 unit
// before the selection, 0 for none. SJ_READING_KEY_PASS: it goes its usual way. Otherwise it is taken, and the first 0 to 2 units of `typed`, as many as
// are returned, replace the selection; with 0 nothing changes.
int32_t sj_reading_key(int32_t layout, uint32_t vk, uint32_t mods, uint16_t before, uint16_t typed[2]);

// Keeps TSF input methods out of such a field while it has the focus by redirecting TSF thread focus to a private document manager whose context sets
// GUID_COMPARTMENT_KEYBOARD_DISABLED (and best-effort GUID_COMPARTMENT_EMPTYCONTEXT), without changing the user's open/close state or using a password/PIN InputScope.
// Re-asserts go through `wake` instead of calling ITfThreadMgr::SetFocus inside ITfThreadMgrEventSink::OnSetFocus. Of the UI thread; all functions take NULL.
typedef struct SjImePause SjImePause;
SjImePause* sj_ime_pause_new(void);
// Restores the previous TSF document manager (if ours still has focus) and releases TSF resources.
void sj_ime_pause_free(SjImePause* h);
// Call when such a field has the focus. `wake` is called with `context` on this thread if another TSF document manager takes focus while held; it only
// schedules a re-check (and sj_ime_pause_hold if the field is still focused). 1 when held on our disabled document, 0 otherwise.
int32_t sj_ime_pause_hold(SjImePause* h, void (*wake)(void* context), void* context);
// The field was left. Restores the previous TSF document manager only if ours still has focus.
void sj_ime_pause_release(SjImePause* h);

// The reading that comes by itself for the word in 詞, in every layout. As SjInspect: of the UI thread, never waits, takes NULL, keeps no text behind.
typedef struct SjReadingFill SjReadingFill;
typedef struct SjReadingFillJob SjReadingFillJob;
typedef struct SjReadingFillReply SjReadingFillReply;
SjReadingFill* sj_reading_fill_new(void);
void sj_reading_fill_free(SjReadingFill* h);

#define SJ_READING_FILL_PUT 1u   // sj_reading_fill_text goes into 注音 now
#define SJ_READING_FILL_WAIT 2u  // take the job when nothing has changed for a moment; without it: do not, or not any more
// What is in the two boxes, after any change of either, and before sj_reading_fill_take. `composing`: an input method is still at work in 詞.
uint32_t sj_reading_fill_seen(
    SjReadingFill* h, const uint16_t* word, uint32_t word_len, const uint16_t* reading, uint32_t reading_len, int32_t composing);
// As sj_user_words_text; `*len` may be 0.
const uint16_t* sj_reading_fill_text(SjReadingFill* h, uint32_t* len);
// 注音 was cleared because its word was added, or the page is left.
void sj_reading_fill_clear(SjReadingFill* h);

// As sj_inspect_take_job, _run, _give_up, _take and _reply_free. sj_reading_fill_take gives 1 when sj_reading_fill_text goes into 注音 now.
SjReadingFillJob* sj_reading_fill_take_job(SjReadingFill* h);
SjReadingFillReply* sj_reading_fill_run(SjReadingFillJob* job);
SjReadingFillReply* sj_reading_fill_give_up(SjReadingFillJob* job);
int32_t sj_reading_fill_take(SjReadingFill* h, SjReadingFillReply* reply);
void sj_reading_fill_reply_free(SjReadingFillReply* reply);

#ifdef __cplusplus
}
#endif
