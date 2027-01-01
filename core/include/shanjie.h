/*
 * shanjie core C ABI (docs/spec/c-abi.md §1). Implemented in core/src/ffi.rs; link libcore.a.
 *
 * Notes for the Swift shell (S3b):
 *  - Output contents are user input. Never pass them to NSLog, print, debugPrint, dump, os_log or any
 *    other logging; never interpolate input text into fatalError / precondition / assert messages.
 *  - Copy every field you need into Swift `String`s in the same call that received the output, then
 *    call shanjie_output_free immediately. Do not keep ShanjieOutput pointers around.
 *  - An engine handle is not thread-safe: only one thread may use it at a time (in the shell, the IMK main thread). Creating one
 *    (shanjie_engine_new*, shanjie_engine_new_shared) and the shanjie_engine_load_* calls may be done on another thread, then the
 *    whole handle is given to the thread that uses it; the first thread does not touch it afterwards. shanjie_engine_free may be called
 *    on any thread when no other call is using the handle. The calls that take no engine may run on any thread: shanjie_rerank_run
 *    and shanjie_rerank_free (S7c-2a, below), shanjie_pred_run and shanjie_pred_free (the prediction row's job, below), and
 *    shanjie_engine_new_shared and shanjie_shared_free (parts shared between engines, below), shanjie_user_words_free, and
 *    shanjie_set_asset_mode and shanjie_asset_mode (the load mode, below).
 *  - Any non-zero return of shanjie_engine_key / shanjie_engine_pick: treat the key as not handled (pass it
 *    through) and do not record it. The non-zero codes of shanjie_engine_rerank_take, shanjie_rerank_run,
 *    shanjie_engine_rerank_apply and the prediction row's shanjie_engine_pred_take, shanjie_pred_run, shanjie_engine_pred_apply do NOT
 *    mean pass-through: they have no key.
 *
 * Return codes: 0 success, 1 a required pointer is NULL, 2 invalid input (data_dir or LM path not
 * UTF-8, ch not a Unicode scalar, kind / layout / mode / profile / rerank level out of range, fuzzy flags with an undefined bit), 3 data load failed
 * (including an unreadable or malformed LM file, and since S2k a missing or mismatching classes.sjc beside
 * it), 4 internal error (caught panic or decode/encode
 * error; the engine has already been reset in discard mode; exception: shanjie_rerank_run and shanjie_pred_run have no engine and
 * reset nothing, and neither do the calls that only read (shanjie_engine_share, shanjie_engine_full_width, shanjie_engine_unfinished_span,
 * shanjie_engine_pred_pending, shanjie_engine_pred_catch_ups, shanjie_engine_rerank_levels, shanjie_engine_rerank_threads,
 * shanjie_engine_learning_status), shanjie_engine_set_rerank_threads, shanjie_engine_trim_memory, or the calls that leave the composition
 * whole when they fail: shanjie_engine_set_punctuation, shanjie_engine_set_left_context, shanjie_engine_set_learning,
 * shanjie_engine_set_learning_read, shanjie_engine_learning_open, shanjie_engine_learning_clear and the shanjie_engine_user_word* calls, which
 * may be called again), 5 SHANJIE_NO_CHANGE (shanjie_engine_rerank_apply, shanjie_engine_pred_apply, shanjie_engine_user_word_add and
 * shanjie_engine_user_words_import only),
 * 6 SHANJIE_FULL, 7 SHANJIE_UNAVAILABLE and 8 SHANJIE_STALE (the shanjie_engine_user_word* calls only). shanjie_engine_load_lm failing leaves the
 * LM state as it was (no LM, or the previously loaded one).
 *
 * Memory and lifetime:
 *  - On a non-zero return, *out is set to NULL (when out itself is non-NULL) and nothing is allocated.
 *  - shanjie_engine_free(NULL), shanjie_output_free(NULL) and shanjie_user_words_free(NULL) do nothing. Freeing twice, or freeing a
 *    pointer this library did not return, is undefined behaviour.
 *  - A ShanjieOutput owns copies of all its strings and of the candidates array; they stay valid
 *    until shanjie_output_free, regardless of later engine_key / engine_reset / engine_set_profile /
 *    engine_load_lm / engine_free calls.
 *
 * Language model (S2c):
 *  - The default profile is chat. The shell picks the profile from the frontmost app (S3b); the core
 *    keeps no app identity. A profile set before any LM is loaded is remembered and applies once loaded.
 *  - shanjie_engine_load_lm needs classes.sjc (the word-class term, docs/spec/decoder.md §3.2) in
 *    the same directory as the model file, built for that model; without it the load fails with 3.
 *  - shanjie_engine_load_lm also reads an optional kn.sjkn (Kneser-Ney side file, docs/spec/decoder.md §3.3) in
 *    the same directory. No such file: nothing changes. A file that exists but cannot be read, or does not
 *    match the model (magic, size, SHA-256, header values), fails the load with 3, never silently ignored.
 *    When it is present and valid it changes the scoring of every vocabulary word. The shipped app has one (kn-v1,
 *    docs/spec/models.md §6.2).
 *  - It reads optional trigram table(s) (docs/spec/decoder.md §3.4, §3.6) the same way:
 *    trigram.sjt3 is the formal profile's (and since v1.4.0 the unified table shared by chat when trigram-chat.sjt3 is absent),
 *    while an optional legacy trigram-chat.sjt3 overrides the chat profile's table when present (load_lm validates the active
 *    profile's table and fails with 3 if malformed; the inactive profile's table is validated lazily on set_profile, which fails
 *    with 3 and leaves state unchanged; a missing table only turns that profile's trigram level off). Both profiles score with kn.sjkn: the chat profile with the side file's
 *    beta, the formal profile with beta 1.0 (FORMAL_KN_BETA in core/src/lm.rs, matching the unified v1.4.0 S1_UF configuration) whatever beta
 *    the file records. The prediction row and the digit scores use the profile's beta too and never a trigram table.
 *    The model file (.sjlm; both SJLM0001 and Dense SJLM0002 v2.0 are supported), its optional index (.sjli; applies only
 *    to SJLM0001 and is ignored beside SJLM0002, which embeds its dense index tables on disk with zero heap index tables),
 *    classes.sjc, kn.sjkn (when present), and the trigram tables
 *    (trigram.sjt3, trigram-chat.sjt3) are validated through a temporary read-only mapping (`TempMapped`), then unmapped and
 *    read on demand via `BlockFile` + the shared 4 KiB `BlockCache` (docs/spec/decoder.md §3.5): these model and index
 *    files must not be overwritten or truncated in place while any `ShanjieShared` handle or engine using them is alive
 *    (runtime unexpected EOF fails closed). On Unix, replace them atomically by rename (as the install paths do); on Windows,
 *    `BlockFile` holds `FILE_SHARE_READ` handles without `FILE_SHARE_DELETE`, so release all engines and `ShanjieShared`
 *    handles (e.g. stop the host, as the Windows installer does) before replacing the files.
 *  - data_dir must hold names-add.tsv (the always-on common proper nouns, docs/spec/lexicon-and-packs.md §1.1, §3) next to overlay-add.tsv and
 *    sandhi-add.tsv: shanjie_engine_new / _new_packs read it into the lexicon and shanjie_engine_load_lm reads it again to cap
 *    its words like overlay-add.tsv's; missing or unreadable, either call fails with 3.
 *  - data_dir may hold lexicon-core.sjlx (the always-on lexicon precompiled, docs/spec/lexicon-binary.md): when it is there,
 *    shanjie_engine_new / _new_packs map it read-only instead of building the lexicon from bopomola-data.txt, overlay-add.tsv,
 *    sandhi-add.tsv and names-add.tsv; a file that fails a check, was built with other settings, or whose header records a size
 *    of one of those texts or variant-order.tsv that differs from the file in data_dir fails with 3 (never the texts instead).
 *    The texts must stay: their sizes are compared; shanjie_engine_new / _new_packs check the word-boost tables against them, and
 *    shanjie_engine_load_lm reads them, for the reading table too (load-derived.sjld below spares the checks and the table it covers).
 *    While anything still holds the mapping
 *    (the engine, or a handle that can outlive it: ShanjieShared, ShanjiePredJob, ShanjieRerankJob when it carries the colloquial
 *    term), it must not be truncated or rewritten in place; replace it as the data files above (rename on Unix, after release on
 *    Windows). No function or parameter changes.
 *  - data_dir may hold predidx-core.sjpi (the prediction index's always-on lexicon part precompiled,
 *    docs/spec/prediction-index-binary.md): when it is not there, shanjie_engine_load_lm builds that part as before; when it is
 *    there, shanjie_engine_load_lm validates it via a temporary mapping (`TempMapped`), then unmaps it and reads it on demand
 *    through `BlockFile` + the shared 4 KiB `BlockCache`. Any failed check, a binding that differs (lexicon-core.sjlx, the model,
 *    or the kn.sjkn or classes.sjc beside the model, there or not), or an always-on lexicon that was not mapped from lexicon-core.sjlx fails with 3 (never a build instead).
 *    The no-truncate/no-rewrite-in-place caller contract is the same as lexicon-core.sjlx above. No function or parameter changes.
 *  - data_dir may hold load-derived.sjld (the reading table and the checks of the word-boost tables precompiled,
 *    docs/spec/load-derived-binary.md): when it is not there, both are worked out from bopomola-data.txt as before; when it is there and
 *    any check of it fails, or the always-on lexicon was not mapped from lexicon-core.sjlx, the engine is made and
 *    shanjie_engine_load_lm fails with 3 (never the text instead). A boost table or a std-exempt.tsv other than the one it was made
 *    with is no failure: that part is worked out from the text. It is read whole when the engine is made and closed. No function or
 *    parameter changes.
 *  - data_dir must hold variant-order.tsv (docs/spec/decoder.md §2.3): `reading TAB less-typed spelling TAB more-typed spelling TAB source` rows that keep the
 *    less-typed spelling's lexicon score below the more-typed one's (the candidate window and the decoder both follow; in the window a less-typed spelling
 *    the user taught keeps its learned place). shanjie_engine_new / _new_packs read it into the lexicon: missing, unreadable, malformed, or a row naming a
 *    spelling the lexicon lacks under that reading fails with 3. shanjie_engine_load_lm reads it again: missing, unreadable or malformed fails with 3 (its
 *    rows were checked against the lexicon at creation). No switch or setting.
 *  - data_dir must also hold std-exempt.tsv (docs/spec/decoder.md §5): shanjie_engine_load_lm reads it, with bopomola-data.txt or load-derived.sjld, to make the
 *    reading table of the n-gram decoder (every single-character word's path score gains a term for a rare reading of that character;
 *    the rows of std-exempt.tsv, syllable TAB character, are readings that cost nothing). Missing, unreadable or malformed, the load fails with 3,
 *    never a silent decoder without the exemptions. The term has no switch or setting of its own.
 *  - data_dir must hold rerank-protect.tsv (docs/spec/lexicon-and-packs.md §2.12): `word TAB reading TAB note` rows, words the semantic rerank may not take
 *    out of the n-gram's first choice. No score or entry changes. shanjie_engine_new / _new_packs read it with the lexicon: missing, unreadable,
 *    malformed, or a row whose word is not in the lexicon under that reading fails with 3. shanjie_engine_load_lm does not read it again.
 *  - data_dir may hold word-boost.tsv (docs/spec/decoder.md §4.8, optional): `word TAB reading TAB layer TAB note` rows (layer `base` or
 *    `school-list`), words whose term gains one fixed value each time a path of the n-gram decoder uses them under that reading (so the
 *    display and the n-gram scores of a rerank job hold it; the candidate window and the prediction row do not).
 *    No entry and no lexicon score changes. Missing: the feature is off and nothing is reported. There but unreadable, malformed, a
 *    (reading, word) twice, a `base` row that is a row of neither bopomola-data.txt nor overlay-add.tsv, or a `school-list` row that is no
 *    `school-list` row of names-add.tsv: shanjie_engine_new / _new_packs fail with 3. shanjie_engine_load_lm does not read it again. No
 *    switch, setting or function of its own.
 *  - Load the LM once at startup while the composition is empty: loading does not recompute the
 *    current display; the next change to the composition decodes with the new model.
 *  - shanjie_engine_reset (every mode) and the automatic reset after code 4 clear the composition only;
 *    the loaded LM and the current profile are kept.
 *  - The logging rules above apply to set_profile snapshots too; never log the LM path either.
 */
#ifndef SHANJIE_H
#define SHANJIE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct { uint32_t kind; uint32_t ch; uint32_t modifiers; } ShanjieKey;
// kind: 1 CHAR, 2 SPACE, 3 ENTER, 4 BACKSPACE, 5 DELETE, 6 ESC, 7 LEFT, 8 RIGHT, 9 UP, 10 DOWN, 11 HOME, 12 END, 13 TAB, 14 PAGE_UP, 15 PAGE_DOWN, 16 KEYPAD
// PAGE_UP / PAGE_DOWN (docs/spec/macos-shell.md §8.6.2): the shell sends them only while the last output had
//   candidate_vertical 1 and no modifier is held. They move the vertical window by nine. With any other state of the
//   engine (no vertical window open, or a modifier) they are not handled (handled 0), change nothing and commit nothing.
// BACKSPACE with OPTION alone (rule 1w, docs/spec/keys-and-composition.md §4.1): under key scheme 0,
//   edits a nonempty composition by word without committing. It passes through on an empty composition
//   or while a candidate window opened under key scheme 1 retains that scheme.
// KEYPAD (NUMPAD-1, docs/spec/keys-and-composition.md): right-hand numeric keypad character key (ch must be one of
//   '0'-'9', '.', '+', '-', '*', '/', '='; any other ch returns SHANJIE_ERR_INVALID = 2 and sets *out = NULL).
//   Empty composition passes through (handled 0); open candidate window / entered prediction row / symbol menu uses
//   unmodified '1'-'9' to pick item 1-9; composing inserts literal ASCII inside the underline (Standard/ETen, or
//   full-width under scheme 1/2 full_width on Zhuyin layouts) or commits best Chinese + char atomically (Flypy/Pinyin).
// ch: Unicode scalar of the keycap without Shift when kind is CHAR, or one of '0'-'9' . + - * / = when kind is KEYPAD; ignored for other kinds
// modifiers: bit0 SHIFT, bit1 CONTROL, bit2 OPTION, bit3 COMMAND, bit4 CAPSLOCK
typedef struct {
  int32_t handled;            // 1 = engine handled it, do not forward; 0 = pass through (insert commit first, then let the key go)
  const char *commit;         // UTF-8 text to insert now; may be "", never NULL
  const char *preedit;        // UTF-8 composition display (pending Zhuyin inserted at the cursor); never NULL
  uint32_t cursor_utf16;      // cursor in preedit, in UTF-16 code units (for NSRange); after the pending syllable
  uint32_t candidate_count;   // candidates in this output: collapsed one page (0-9), expanded the visible rows (up to 5 x candidate_columns); also the prediction row (1-9, see candidate_selected)
  const char *const *candidates; // NULL when candidate_count is 0
  int32_t candidate_selected; // selection within this output's candidates; -1 when candidates are closed. -1 with candidate_count > 0 is the V3 prediction row, not entered (no highlight; the shell numbers only the first cell, with the Tab glyph, docs/spec/prediction.md §8; columns 0, first 0, total = count); >= 0 is the candidate window or the entered prediction row
  uint32_t candidate_columns; // 0 = collapsed single row; > 0 = expanded, 9 (horizontal 5x9 grid) or 3 (vertical 3x9 expanded window)
  uint32_t candidate_first;   // position of candidates[0] in the whole list; 0 when closed (and for the prediction row)
  uint32_t candidate_total;   // length of the whole list; 0 when closed (the prediction row: its length)
  uint32_t candidate_vertical; // 0 = horizontal, or no candidates; 1 = vertical candidate window (candidate_columns is 0 when collapsed, 3 when 3-column expanded; up to 9 or 27 items from candidate_first; fixed when the window opened); 2 = vertical prediction row, entered or not (follows the current setting on every output; candidate_columns 0, first 0). Appended last.
  uint32_t english_run_utf16_start; // UTF-16 offset in preedit where the open English run starts (docs/spec/english-mixed.md §4.6); 0 when no run is open. Appended last.
  uint32_t english_run_utf16_len;   // UTF-16 length of the open English run in preedit; 0 when no run is open. Appended last.
  uint32_t active_span_utf16_start; // UTF-16 offset in preedit of the active word/span (docs/spec/keys-and-composition.md §4.3, §6.1; docs/spec/windows-tip.md §3.10, §4.4); when closed with decoded syllables, aligns to min(cursor, len - 1) under key_scheme 1 or candidate_forward (keeping the last decoded word at sentence end) and cursor == 0 ? 0 : min(cursor - 1, len - 1) otherwise; 0 when preedit is empty. Appended last.
  uint32_t active_span_utf16_len;   // UTF-16 length of the active word/span in preedit (same closed-state target rule as active_span_utf16_start); 0 when preedit is empty. Appended last.
  uint32_t candidate_keys;          // labels of the numbered cells (docs/spec/keys-and-composition.md §4.1.6): 0 the digits 1-9, also when no cell is numbered; 1 a s d f g h j k l. Appended last.
  uint32_t user_word_marking;       // 1 while a part of the composition is marked (docs/spec/keys-and-composition.md §4.1.7); active_span_utf16_* is that part then, and no window is open. Appended last.
  uint32_t user_word_result;        // SHANJIE_WORD_*: what Enter did with the marked word, in the output of that key alone; 0 in every other. Appended last.
} ShanjieOutput;
#define SHANJIE_WORD_ADDED 1u       // it is in the list now; the composition stays, as with every result
#define SHANJIE_WORD_ALREADY 2u     // it was in the list before
#define SHANJIE_WORD_INVALID 3u     // not 2 to 8 Han characters
#define SHANJIE_WORD_NOT_HERE 4u    // learning is off, or was off for a part of this composition
#define SHANJIE_WORD_FAILED 5u      // the file could not be written
#define SHANJIE_WORD_FULL 6u        // the list is full
#define SHANJIE_WORD_UNAVAILABLE 7u // the file cannot be used now, or shanjie_engine_user_words_open was not called
typedef struct ShanjieEngine ShanjieEngine;

int32_t shanjie_engine_new(const char *data_dir, uint32_t layout, ShanjieEngine **out); // layout 0 standard, 1 ETen, 2 Shuangpin (Double Pinyin, default Microsoft Double Pinyin), 3 Pinyin (toneless continuous Hanyu Pinyin)
#define SHANJIE_PACK_ACG 1u     // bit0 of the packs mask below
#define SHANJIE_PACK_QUOTES 2u  // bit1: the classic quote pack (docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2)
#define SHANJIE_PACK_IT  4u     // bit2: the IT+AI pack, docs/spec/lexicon-and-packs.md §4.1
#define SHANJIE_PACK_MEME 8u    // bit3: the meme and livestream slang pack, docs/spec/lexicon-and-packs.md §4.1, §9
#define SHANJIE_PACK_BEAUTY 16u // bit4: the beauty and skincare pack, docs/spec/lexicon-and-packs.md §4.1, §8
#define SHANJIE_PACK_MEDICAL 32u // bit5: the medical and drug-name pack, docs/spec/lexicon-and-packs.md §4.1
#define SHANJIE_PACK_LEGAL 64u   // bit6: the law and regulation pack, docs/spec/lexicon-and-packs.md §4.1
#define SHANJIE_PACK_ASTRO 128u  // bit7: the astrology and divination pack, docs/spec/lexicon-and-packs.md §4.1, §12
#define SHANJIE_PACK_ACGMEME 256u // bit8: the anime meme quotes pack, docs/spec/lexicon-and-packs.md §4.1, §13
#define SHANJIE_PACK_DEFAULT 29u // the packs that are on when nobody chose any (ACG, IT+AI, meme, beauty): the mask data_dir/packs-default.sjpk is made
                                 // for (docs/spec/pack-layer-binary.md); with any other the packs' files are read
// acg-pack (docs/spec/lexicon-and-packs.md §4.1, §4.2): word packs. packs is a bit mask (SHANJIE_PACK_ACG = ACG, packs_dir/acg-add.tsv;
//   SHANJIE_PACK_QUOTES = classic quotes, packs_dir/quotes-add.tsv; SHANJIE_PACK_IT = IT+AI, packs_dir/it-add.tsv; SHANJIE_PACK_MEME = meme, packs_dir/meme-add.tsv; SHANJIE_PACK_BEAUTY = beauty, packs_dir/beauty-add.tsv; SHANJIE_PACK_MEDICAL = medical, packs_dir/medical-add.tsv; SHANJIE_PACK_LEGAL = legal, packs_dir/legal-add.tsv; SHANJIE_PACK_ASTRO = astrology and divination, packs_dir/astro-add.tsv; SHANJIE_PACK_ACGMEME = anime meme quotes, packs_dir/acgmeme-add.tsv; the files are read
//   in that order (ACG, quotes, IT, meme, beauty, medical, legal, astro, acgmeme), the bits combine; a pack's optional <pack>-protect.tsv is read with it, only when that pack's -add.tsv is there, docs/spec/lexicon-and-packs.md §2.12, and a broken one makes new_packs return 3);
//   the rows are a layer over the always-on lexicon (docs/spec/lexicon-and-packs.md §1.5), made when the engine is created, so the set
//   is fixed for the engine's life: the shell turns a pack on or off by creating another engine (shanjie_engine_new_shared below builds
//   one from the first one's loaded parts and its always-on lexicon: only the layer is built). A layout change needs no other engine
//   (shanjie_engine_set_layout below). packs 0 ignores packs_dir (may be NULL)
//   and is exactly shanjie_engine_new; a missing pack file contributes nothing (same engine as without it).
//   A pack may also have a word-boost table, packs_dir/<pack>-boost.tsv (docs/spec/decoder.md §4.8, docs/spec/lexicon-and-packs.md §4.4): read
//   at engine creation only when the pack is loaded (its bit in the mask and its -add.tsv present), merged with data_dir/word-boost.tsv; a missing table contributes nothing, a table
//   that breaks a rule of word-boost.tsv (or is a pack table with a layer other than base, or repeats a (reading, word) of another table) is 3.
//   2 for a bit outside the mask (SHANJIE_PACK_ACG | SHANJIE_PACK_QUOTES | SHANJIE_PACK_IT | SHANJIE_PACK_MEME | SHANJIE_PACK_BEAUTY | SHANJIE_PACK_MEDICAL | SHANJIE_PACK_LEGAL | SHANJIE_PACK_ASTRO | SHANJIE_PACK_ACGMEME) or a non-UTF-8 data_dir or packs_dir, 1 for a NULL packs_dir with a non-zero mask, 3 when a pack file exists but cannot
//   be read or parsed. The anime pack's words keep the pack file's score (not capped) and are unknown to the LM when decoding (pack-oov);
//   the quote pack's, the IT+AI pack's, the meme pack's, the beauty pack's, the medical pack's, the legal pack's, the astrology pack's and the anime meme quotes pack's words are capped at their corpus frequency like the overlay.
int32_t shanjie_engine_new_packs(const char *data_dir, uint32_t layout, const char *packs_dir, uint32_t packs, ShanjieEngine **out);
void    shanjie_engine_free(ShanjieEngine *engine);
int32_t shanjie_engine_key(ShanjieEngine *engine, ShanjieKey key, ShanjieOutput **out);
// ENTER (docs/spec/keys-and-composition.md §4.1, §7.1): with the candidate window open or the
//   prediction row entered, ENTER and SHIFT+ENTER select (rules 6, 1d). Otherwise ENTER commits the composition as
//   shown, unfinished zhuyin symbols included, as their raw keys when set_english_raw_preedit shows them so (rules 12a, 19), and SHIFT+ENTER commits the same and then passes the
//   key on (handled = 0, commit non-empty; rules 12b, 19a), so the app gets its line break. COMMAND, OPTION and
//   CONTROL+ENTER pass through unchanged (rule 1).
// OPTION (docs/spec/keys-and-composition.md §4.1 rules 1 and 1o, §8.1): a key with OPTION, COMMAND or CAPSLOCK, or with CONTROL other than
//   CONTROL+\ (key_scheme 0 and 2, outside the ASCII state), passes through (handled = 0, commit empty) and changes no state at all (rule 1). Exceptions: (a) rule 1o, outside the
//   ASCII state (set_ascii 0): a CHAR key with OPTION, or OPTION+SHIFT, and none of COMMAND, CONTROL, CAPSLOCK, whose ch is one of
//   ` 1-0 - = [ ] \ ; ' , . / or a-z (the unshifted US keycap; SHIFT is the modifier bit). With no unfinished syllable, no open
//   candidate window or backtick leader and the prediction row not entered, the key's full-width character (the table
//   of §8.1: OPTION+; is U+FF1B, OPTION+SHIFT+; is U+FF1A, a letter is the full-width letter) goes into the composition as a
//   punctuation unit, as rule 2 puts one in (handled = 1, commit empty). An open English run or digit run ends first, as for CONTROL's
//   marks (rule 1m), and the character goes in behind it; commit is non-empty only when the run's end reaches the composition cap. With
//   Flypy an open English run ends and is sent together with the character. In every other state the key is eaten: handled = 1, commit
//   empty, the other output fields are those of the output before, and no state changes (any number of such keys in a key sequence
//   leave every later output as it would be without them). (b) Under key_scheme 1 on Zhuyin layouts (layout <= 1), while composing
//   (or with a candidate window or backtick leader open) in Chinese mode, SHIFT+CAPSLOCK+letter bypasses rule 1 so rule 2n / full-width
//   Shift+letter emits lower-case (`a`-`z` or `ａ`-`ｚ`), an open English run pushes lower-case, `drun` settles by screen, and an open
//   candidate window eats it; in idle ASCII full-width mode under key_scheme 1 (layout <= 1), printable CAPSLOCK / SHIFT+CAPSLOCK
//   keys also bypass rule 1 to commit pure Unicode full-width ASCII directly with an empty preedit.
// s3b2 (docs/spec/macos-shell.md §8.1): mouse pick. index is a position in the last
//   output's candidates; the core chooses candidate_first + index through the same path as ENTER, so
//   learning behaves identically (a candidate pick also keeps the words outside its span as they were shown:
//   docs/spec/keys-and-composition.md §6.3). V3 (docs/spec/prediction.md §1.1): with the candidate window
//   closed and a prediction row showing (entered or not), pick(index) selects that row's item (index
//   counts from 0 in the row; the click is an explicit choice). docs/spec/learning.md §4.3: the pick is learned like a
//   candidate-window re-pick (nothing displaced) at the commit, when learning is on at the pick and at the commit.
//   Predict-down (docs/spec/prediction.md §5): a window opened while a passive prediction row was showing lists
//   the row's items first, in the row's order; picking one of them (or its digit, or ENTER on it) is picking it from the
//   row, the same as the call above, then the window closes. One whose reading is exactly the typed syllables before the
//   cursor is the lexicon's candidate for that span, and picking it is a re-pick (docs/spec/prediction.md §5). Any
//   prediction pick, from the row or the window, keeps the words left of its span as shown (docs/spec/keys-and-composition.md §6.3).
//   1 when engine or out is NULL; 2 when there is neither a candidate window nor a prediction row, or
//   index is outside that output (state unchanged); 4 internal (engine reset). *out is NULL on any error.
int32_t shanjie_engine_pick(ShanjieEngine *engine, uint32_t index, ShanjieOutput **out);
// insert_symbol (docs/spec/c-abi.md, WIN-PUNCT-KEYPAD-1): directly inserts a UTF-8 punctuation/symbol string
//   (1..=8 Unicode scalars, 1..=16 UTF-16 code units, 1..=32 UTF-8 bytes; rejects C0/DEL/C1 controls,
//   U+2028/U+2029, and BiDi controls U+202A..=U+202E / U+2066..=U+2069) without learning the symbol itself.
//   Clears any pending/owed prediction state before dispatching. Under Standard / ETen: settles an open digit
//   run by screen (keeping visible digits before the symbol) or an open English run, drops any unfinished Zhuyin
//   tail, commits directly when idle (clearing left context) or inserts a PUNCT_PREFIX token at the cursor
//   (prepending any overflow commit). Under Flypy / Pinyin: commits [composition] + symbol atomically and clears.
//   Strict error order: *out set to NULL whenever out != NULL; 1 if engine, utf8, or out is NULL; 2 if len == 0
//   or len > 32 (checked before reading utf8) or invalid UTF-8 / disallowed code point (state unchanged);
//   4 internal error (engine reset in discard mode).
int32_t shanjie_engine_insert_symbol(ShanjieEngine *engine, const uint8_t *utf8, size_t len, ShanjieOutput **out);
int32_t shanjie_engine_reset(ShanjieEngine *engine, uint32_t mode, ShanjieOutput **out); // mode 0 commit what is shown (unfinished zhuyin included, like ENTER; an open English run goes out in its writing, docs/spec/english-mixed.md §4.4, like ENTER too) then clear, 1 discard, 2 drop the unfinished syllable (every unfinished unit of the abbreviation composer, what ESC clears under rule 12) and then as mode 0 ("" when there was nothing else); any other value returns 2
void    shanjie_output_free(ShanjieOutput *output);
// S2c / TRIGRAM-SLIM-2A (docs/spec/c-abi.md, docs/spec/models.md §2.2, §3.4):
//   load_lm validates the active profile's optional trigram table beside bigram.sjlm (chat: trigram-chat.sjt3 if present,
//   else unified trigram.sjt3 shared with formal; formal: trigram.sjt3) via TempMapped then reads it through BlockFile + BlockCache,
//   and defers the inactive profile's distinct table until shanjie_engine_set_profile switches to it.
//   set_profile returns 0 with a snapshot (handled 1, commit ""), 1 NULL, 2 profile > 1 (state unchanged), 3 if lazy-loading
//   the target profile's trigram table fails (*out is NULL; previous profile and composition stay intact without resetting the
//   engine), or 4 internal (engine reset).
int32_t shanjie_engine_load_lm(ShanjieEngine *engine, const char *path);               // does not change the current display
int32_t shanjie_engine_set_profile(ShanjieEngine *engine, uint32_t profile, ShanjieOutput **out); // 0 chat (default), 1 formal; recomputes and returns a snapshot (handled 1, commit "")
// sw (docs/spec/decoder.md §2.4): set_demote 0 or 1 (2 otherwise, state unchanged), like
//   set_profile in its codes and its snapshot: it recomputes the current composition and returns it
//   (handled 1, commit ""), so a toggle in the menu shows at once; 1 when engine or out is NULL.
//   Default 1 at engine creation. With 1, the entries of data_dir/demote.tsv are subtracted from the
//   matching word's score in the bigram decode and in the total of a composition with fixed words.
//   demote.tsv is required like the other data files: shanjie_engine_new returns 3 when it is missing,
//   malformed, or has a row naming no entry of the lexicon (a reading or word the lexicon lacks);
//   variant-order.tsv (docs/spec/decoder.md §2.3) is required the same way and is not affected by this switch.
//   0 treats every delta as 0, bit-identical to a lexicon without the file. No effect without a loaded
//   model. The shell wires it to the "avoid ranking sensitive words first" menu item.
int32_t shanjie_engine_set_demote(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; recomputes and returns a snapshot (handled 1, commit "")
// V3 (docs/spec/prediction.md §7): set_prediction 0 or 1 (2 otherwise, state unchanged), like
//   set_demote in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL. Default 1.
//   0 clears the prediction row (an entered row is left) and computes none; 1 recomputes it, so a row that
//   fits the display conditions shows in the returned snapshot. Under Flypy (layout 2) it controls multi-syllable
//   phrase prefix and longer trailing-key completions and refreshes the open candidate snapshot. No effect without a loaded model.
int32_t shanjie_engine_set_prediction(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot
// candidate-vertical (docs/spec/macos-shell.md §8.6.2): set_candidate_vertical 0 or 1 (2 otherwise, state
//   unchanged), default 0, like set_prediction in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is
//   NULL. It sets the orientation of the candidate windows that open from now on (the Space/Down that opens the window,
//   and the punctuation window). A window that is already open (including an expanded grid) keeps the orientation it
//   opened with, so the snapshot equals the output before the call. The prediction row has no opening: it follows the
//   current setting on every output, so a row on screen is re-rendered in the new orientation in the snapshot (value 2
//   when vertical). In the entered vertical row Up / Down move the selection (stopping at both ends). Call it after every engine creation, like set_prediction.
int32_t shanjie_engine_set_candidate_vertical(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot
// candidate-forward (docs/spec/keys-and-composition.md §6.1): set_candidate_forward 0 or 1 (2 otherwise, state unchanged), default 0, like
//   set_candidate_vertical in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL. With 1 under key_scheme 0 (and 2, which keeps scheme 0's rules),
//   Space and Down on a composition with no unfinished syllable open the window over rule 15d's range (rightward from the cursor; the
//   last unit when the cursor is at the end) with the item shown over its span first, and a pick moves the cursor to the end of its span,
//   as Down does under key_scheme 1; the keys inside the window stay key_scheme 0's. key_scheme 1 ignores it. When no window is open,
//   closed-state active_span_utf16_* also aligns to the decoded word at min(cursor, len - 1) (matching key_scheme 1, keeping the last
//   decoded word at sentence end), so toggling while closed immediately updates active_span_utf16_* in the returned snapshot; a window
//   already open keeps the range and active_span it opened with, so its snapshot equals the output before the call. Call it after every
//   engine creation, like set_candidate_vertical.
int32_t shanjie_engine_set_candidate_forward(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot
// ctrl-punct (docs/spec/keys-and-composition.md §4.1.1, §4.1.5): set_ctrl_punct 0, 1 or 2 (2 otherwise, state unchanged), default 0, like
//   set_candidate_vertical in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL. With 1 under key_scheme 0,
//   rule 1m's 11 keys (Ctrl+, . ; ' [ ] and Ctrl+Shift+1 / ; [ ]) put their full-width mark in as under key_scheme 1, in every layout, with
//   the same conditions (not in the ASCII state; an open English run or digit-showing run ends first, then the mark); Ctrl+\ stays key_scheme 0's rule 2
//   (outside the ASCII state; in it, it passes on like the 11 keys).
//   key_scheme 1 has them with 0 and 1 alike. With 2 no key_scheme takes the 11 keys: they pass on to the app (rule 1). Nothing shown changes, so apart from handled 1 and commit "" the snapshot equals the output before the call. Call it after every engine creation.
int32_t shanjie_engine_set_ctrl_punct(ShanjieEngine *engine, uint32_t mode, ShanjieOutput **out); // 0, 1 or 2; returns a snapshot
// The key-habit details (docs/spec/keys-and-composition.md §4.1.5): one key of a key_scheme set apart from it. Default 0, which follows key_scheme; codes
//   and snapshot like set_ctrl_punct (2 for a value not listed, state unchanged). Zhuyin layouts only: Flypy and Pinyin ignore all three. Not in the
//   ASCII state. Call them after every engine creation.
//   - set_shift_punct: Shift+symbol under key_scheme 1. 1: full-width as under key_scheme 0 (set_punct_layout and set_half_punct included; a key without a
//     mark there, a window open and the full-width state are as with 0). key_scheme 0 and 2 ignore it.
//   - set_backtick_key: the plain backtick. 1: `·` as under key_scheme 0; 2: the backtick leader of key_scheme 1 (its 42 keys). set_symbol_menu(1) comes
//     first. When the new value has no leader, an open one closes in the returned snapshot.
//   - set_shift_letter: SHIFT+letter in a composition. 1: a half-width upper-case letter unit as under key_scheme 1; 2: an English run as under
//     key_scheme 0 with set_english(1) (where no run can open, as with 0). CapsLock+SHIFT+letter and the full-width state stay as they are.
int32_t shanjie_engine_set_shift_punct(ShanjieEngine *engine, uint32_t mode, ShanjieOutput **out);   // 0 or 1; returns a snapshot
int32_t shanjie_engine_set_backtick_key(ShanjieEngine *engine, uint32_t mode, ShanjieOutput **out);  // 0, 1 or 2; returns a snapshot
int32_t shanjie_engine_set_shift_letter(ShanjieEngine *engine, uint32_t mode, ShanjieOutput **out);  // 0, 1 or 2; returns a snapshot
// selection-keys (docs/spec/keys-and-composition.md §4.1.6): set_selection_keys 0 or 1 (2 otherwise, state unchanged), default 0, like
//   set_candidate_vertical in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL. With 1 on the Zhuyin layouts
//   (Standard / ETen) outside the ASCII state, while a candidate window or symbol menu is open or the prediction row is entered, an unmodified
//   CHAR of a s d f g h j k l is taken as 1-9. The digits and the KEYPAD keep picking. Shuangpin and Pinyin ignore it: there the letters go on typing
//   while the list is shown. The shell labels the cells by the output's candidate_keys, never by the setting. The snapshot equals the output
//   before the call apart from handled 1, commit "" and candidate_keys. Survives reset; call it after every engine creation.
int32_t shanjie_engine_set_selection_keys(ShanjieEngine *engine, uint32_t keys, ShanjieOutput **out); // 0 digits, 1 also asdfghjkl; returns a snapshot
// marking (docs/spec/keys-and-composition.md §4.1.7): set_user_word_marking 0 or 1 (2 otherwise, state unchanged), default 0, like
//   set_candidate_vertical in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL. With 1 on the Zhuyin layouts
//   (Standard / ETen) SHIFT with LEFT, RIGHT, HOME and END marks from where the cursor was to where it goes; the output has user_word_marking 1.
//   Then ENTER (SHIFT or not) adds the marked word to the user's words and commits nothing: the output has user_word_result. ESC takes the mark away,
//   BACKSPACE and DELETE delete what is marked, and any other key that is not passed on takes the mark away first. While user_word_marking is 1 the shell
//   sends ENTER without waiting for a rerank job. The key says nothing about being held down: after an output with a user_word_result the shell
//   must swallow the repeats of that ENTER until it is released, or they commit. The call itself takes a mark away. Shuangpin and Pinyin
//   ignore it. Survives reset; call it after every engine creation.
int32_t shanjie_engine_set_user_word_marking(ShanjieEngine *engine, uint32_t on, ShanjieOutput **out); // 0 or 1; returns a snapshot
// symbol-menu (docs/spec/keys-and-composition.md §4.1.2): set_symbol_menu 0 or 1 (2 otherwise, state unchanged), like
//   set_candidate_vertical in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL. When never called,
//   the default is `key_scheme == 2` (off on schemes 0 and 1, on on scheme 2). With 1 on Zhuyin layouts (Standard / ETen) outside
//   the ASCII state, plain backtick (`` ` ``) opens the two-level symbol menu loaded from `chewing-symbols.dat` (and under scheme 2
//   also `Ctrl+0` / `Ctrl+1`; schemes 0 and 1 never claim `Ctrl+0` / `Ctrl+1`). Turning it off (or switching key_scheme so it becomes
//   off) while a symbol menu window is open closes the symbol menu immediately in the returned snapshot. Survives reset like set_ctrl_punct.
//   Flypy and Pinyin layouts ignore it and keep their `PunctPopup::Leader` backtick behavior. Call it after every engine creation.
int32_t shanjie_engine_set_symbol_menu(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot
// space-behavior (docs/spec/keys-and-composition.md §4.1.4): set_space_behavior 0, 1 or 2 (2 otherwise, state unchanged), default 0, like
//   set_candidate_vertical in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL. What a plain Space does on a
//   composition with no unfinished syllable, window, entered row or digit run, in every key scheme, Zhuyin layouts only: 0 the rules as they are
//   (15, 15m, 16a); 1 with the cursor at the end, commit what is shown (as Enter: no decode again) and a space, elsewhere a space unit; 2 a space
//   unit at the cursor (key_scheme 1's rule 15m). An open English run ends and the space follows in the same press. The space is U+3000 in
//   key_scheme 1 or 2's full-width state (Zhuyin layouts), else a half-width one. Nothing shown changes. Call it after every engine creation.
int32_t shanjie_engine_set_space_behavior(ShanjieEngine *engine, uint32_t behavior, ShanjieOutput **out); // 0, 1 or 2; returns a snapshot
// key-scheme (docs/spec/keys-and-composition.md §4.1, the `m` rows): set_key_scheme 0, 1 or 2 (2 otherwise, state unchanged), default 0, like
//   set_candidate_vertical in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL. 0 is the key rules
//   as they are (the macOS shell never calls this). 1 adds the Microsoft Zhuyin habits the Windows text service uses: Enter and Shift+Enter
//   do nothing on an unfinished syllable; Shift+letter types a half-width upper-case letter in a composition (dropping an unfinished syllable);
//   all 21 Shift+<symbol> keys and the 5 plain non-Zhuyin/non-tone symbol keys (`[ ] \ ' =`; ETen keeps `'` and `=` as Zhuyin) follow rule 2m
//   and produce half-width ASCII (bypassing `set_punct_layout`, `set_half_punct`, and Mac rule 2: passed on in S0, committed in S1 alone, inserted
//   into the composition in S2, eaten with window kept open in S3); plain backtick (`` ` ``, modifiers 0, outside ASCII mode) follows rule 2b
//   and opens a leader showing underlined `` ` `` at the cursor (dropping an unfinished syllable in S1 including `drun_is_s1()`, eaten no-op in S3),
//   where any of the 42 measured follow-up keys (11 plain symbols `` ` - = [ ] \ ; ' , . / `` -> `‵－＝［］＼；、，。／`, 10 plain digits `0..9` -> `０..９`,
//   and 21 Shift+<symbol/digit> -> `～！＠＃＄％︿＆＊（）＿＋｛｝｜：＂＜＞？`) inserts the full-width unit into the composition (under Flypy/Pinyin, `layout` 2/3,
//   entering the leader first settles any open Flypy English run into a confirmed token, plain `` ` `` also opens the backtick leader in schemes 0/2 when half_punct bit 21 is off,
//   Ctrl+\ in schemes 0/2 commits prefix + `、` directly from both Leader and Window, and any other follow-up key whose active punctuation candidate list has > 1 entries
//   opens a temporary PunctPopup window appended to `preedit` before committing `prefix + chosen`, while <= 1 entries commits immediately; regular punctuation keys still
//   commit immediately), `Enter`/`Shift+Enter` commits the composition including literal `` ` `` (for Pinyin, best decoded Chinese + `` ` ``, matching Pinyin punctuation commits, while `reset(Commit)` commits raw preedit + suffix), `Esc`/`Backspace` (and Option+Backspace in scheme 0) cancels only the
//   leader/popup, rule 1m drops the leader/popup and inserts/commits its mark, and other unhandled non-modifier/Shift keys (Space/Tab/arrows/letters/`0`/other punctuation) are eaten no-op in both Leader and PunctPopup::Window across all schemes; Space and the tone keys in S2 type a space or tone mark unit (with an unfinished
//   syllable they complete it, rule 10); Tab does nothing; rule 1m maps the 6 measured `Ctrl+<symbol>` keys (`Ctrl+,` `，`, `Ctrl+.` `。`, `Ctrl+;` `；`,
//   `Ctrl+'` `、`, `Ctrl+[` `【`, `Ctrl+]` `】`) and 5 measured `Ctrl+Shift+<symbol>` keys (`Ctrl+Shift+1` `！`, `Ctrl+Shift+/` `？`, `Ctrl+Shift+;` `：`,
//   `Ctrl+Shift+[` `｛`, `Ctrl+Shift+]` `｝`) to full-width marks in the composition, while `Ctrl+\` and all other `Ctrl`/`Ctrl+Shift` keys pass through (rule 1);
//   Shift+Enter sends the composition and is handled (no line break); Up in a composition swaps the character before the cursor
//   (rule 16u: the third item of [the character shown, then the syllable's single characters in lexicon order], then the second, each a pick of that
//   one character as the candidate window would make it; the third press opens the single-character window at `cursor - 1` with the shown character first
//   and selected), and Down opens the window anchored by cursor (rule 15d: when `cursor < len`, starting at `cursor` rightward to the next punctuation;
//   when `cursor == len`, taking the last unit `len - 1`; without prepending prediction-row items, and placing the item shown over its span first and
//   selected; picking a candidate of length `l` moves `cursor` to `start + l`). Where such a key would otherwise be passed on after dropping
//   an unfinished syllable (Shift+letter, or any rule 2m symbol with nothing but the unfinished syllable), the core puts the character in
//   `commit` and returns handled 1 instead. Under scheme 1, opening candidates on a punctuation unit looks up the active punctuation candidate table
//   (installed via `shanjie_engine_set_punctuation`, or the built-in default table plus the scheme-1 `MS_DEFAULT_PUNCT` rows for `【`, `】`, `；`, `｛`, `｝`, `［`, `］`
//   when `set_punctuation` has not been called), while rule 2m half-width ASCII units still list only the typed character itself (no half-to-full expansion). A vertical candidate window that opens under 1 moves by whole pages
//   (candidate_first is always a multiple of 9): Up/Down wrap around the whole list, Space and Page Down turn to the next page (selecting its first
//   row; after the last page, the first), Page Up the previous (before the first page, the last), End goes to the last row, Shift+Enter closes the window
//   and keeps the composition, and Backspace, Tab, Left, Right, Home, Delete, Zhuyin keys, Shift+letter (set_english 0 or 1 alike) and all rule 2m symbol keys are
//   eaten with the window left open. Under scheme 1:
//   (a) the composition cap is the same 128 units as under the other schemes; (b) a tone key (3 4 6 7) on
//   a single pending syllable that is missing from the lexicon (and not accepted by fuzzy/sandhi/revert) keeps the unconverted tone mark on the
//   pending syllable and highlights the entire preedit segment (active_span_utf16_start = 0, active_span_utf16_len = preedit UTF-16 length), where
//   Backspace removes the tone first, a Zhuyin key clears it and continues, Esc clears pending, and Enter/Shift+Enter do nothing; and (c) S1
//   Shift+letter drops the unfinished syllable (including a digit-layer run showing only unfinished Zhuyin with no digits) and commits/inserts the
//   upper-case letter even when set_english is 1 (S0 Shift+letter with set_english 1 still opens an English run). The scheme in force for a key is read once when the key arrives: the one the open window opened with, else the
//   current setting. So a window that is already open keeps its scheme for every key, also for the keys it closes under and lets go on (Ctrl+, Ctrl+.
//   Shift+letter, Tab, Space ...); a setting changed with a window open reaches the next key after the window closed. Call it after every engine
//   creation, like set_candidate_vertical.
//   2 (docs/spec/keys-and-composition.md §4.1.2) is scheme 0 with libchewing's habits added, for the Linux shells; switching to 0 or 2 drops the pend_tone of scheme 1 and an open backtick leader (kept with set_backtick_key(2)), any key_scheme change drops an active Flypy/Pinyin PunctPopup::Leader (and closes an open symbol menu when symbol_menu_enabled() becomes false), and any open PunctPopup::Window remains latched to its opening scheme. Everything under
//   scheme 2 that differs from 0: (a) with no unfinished syllable and no window open and the symbol menu enabled (default on under scheme 2; configurable across schemes via `shanjie_engine_set_symbol_menu`), the plain backtick (`` ` ``), Control+0 and Control+1 (outside the ASCII state) open the symbol menu, a
//   window of candidates of its own: the first level is the entries of the file `chewing-symbols.dat` in the data folder (libchewing-data's symbols.dat: 22 entries, each a symbol or a category), choosing a
//   category (digit, Enter, mouse pick) opens its symbols as the second level, choosing a symbol inserts it at the cursor as a punctuation unit (reading starts with the punctuation prefix, so it is
//   never learned or added as a word) and closes the menu; Esc or Backspace closes the whole menu at either level; the menu takes the keys of a window (1-9, Space, Enter, Esc, Backspace, the arrows,
//   Page Up / Down), passes through Rule 1 modifiers (`Option`, `Command`, `CapsLock` except scheme-1 Zhuyin `CapsLock+Shift+letter`, and `Ctrl+Keypad`) without closing the menu, and eats every other key. An unfinished syllable, an open window, or a missing, oversized (> 64 KiB) or non-UTF-8 file (an empty menu) makes the trigger keys eaten with no change.
//   (b) Shift+Space toggles the full-width state (`set_full_width`, `full_width`) when nothing is unfinished and no run, row or digit run is open, also in the ASCII state; with a window open it is eaten; with an
//   unfinished syllable it is the Space that closes it. With the state on: Space on an empty composition sends U+3000; Shift+letter is the full-width capital (sent at once, or a unit of the composition); in the
//   ASCII state every printable character (and Space) settles the open run and goes in as a full-width unit. (c) With `set_punct_layout(2)` the punctuation keys are libchewing's (docs/spec/keys-and-composition.md §8.1)
//   and Down on a mark lists the row of libchewing's 55-row table that has it, the mark first, unless `set_punctuation` installed a table. The Flypy and Pinyin layouts keep scheme 0's rules apart from layout 2 and 3's keys (plus `CHEWING_DOWN_ROWS` in the `PunctPopup` backtick leader under layout 2 when no custom table is installed).
int32_t shanjie_engine_set_key_scheme(ShanjieEngine *engine, uint32_t scheme, ShanjieOutput **out); // 0, 1 or 2; returns a snapshot
// full-width (docs/spec/keys-and-composition.md §4.1.1, §4.1.2): set_full_width 0 or 1 (2 otherwise, state unchanged), default 0, like set_candidate_vertical in its codes and its snapshot (handled 1, commit "";
//   nothing shown changes); 1 when engine or out is NULL. The state changes keys under key schemes 1 and 2 on Zhuyin layouts (layout <= 1; scheme 1 uses pure Unicode full-width U+3000 / U+FF01..U+FF5E,
//   including idle ASCII direct-commit with empty preedit and S0/S1/S2 rule 2m + Space full-width; scheme 2 keeps libchewing's 9 overrides); it survives reset and commit like set_ascii. The shell, which keeps
//   the state per owner, sets it before every key and reads it back with full_width after the key (Shift+Space toggles it when no unfinished syllable, backtick leader, run, row or digit run is open); the same
//   value again clears nothing (the short-word mark stays). full_width writes 0 or 1 to *on, changes nothing (a 4 resets nothing); 1 when engine or on is NULL.
int32_t shanjie_engine_set_full_width(ShanjieEngine *engine, uint32_t on, ShanjieOutput **out); // 0 or 1; returns a snapshot
int32_t shanjie_engine_full_width(ShanjieEngine *engine, uint32_t *on); // reads the state
// full-width-keys (docs/spec/keys-and-composition.md §4.1.1): set_full_width_keys 0 or 1 (default; 2 otherwise, state unchanged; 1 when engine or out
//   is NULL). 0 is for a shell that cannot show the full-width state: under key_scheme 1 Shift+Space is a Space that never commits the composition,
//   and every CapsLock key passes through, CapsLock+Shift+letter in a composition included. It does not change the full-width state; with that state
//   set on by the shell all the same, the idle ASCII state still sends full-width characters, CapsLock or not.
int32_t shanjie_engine_set_full_width_keys(ShanjieEngine *engine, uint32_t on, ShanjieOutput **out); // 0 or 1; returns a snapshot
// vertical-expand (docs/spec/keys-and-composition.md §4.1.1, §4.3): set_vertical_expand 0 (default) or 1 (2 otherwise, state
//   unchanged; 1 when engine or out is NULL). Latched on window open: when 1 and the window opened under key_scheme 1 and
//   candidate_vertical 1 with candidate_total > 9, Tab, Shift+Tab or Right expands into 3x9 columns (candidate_columns = 3,
//   candidate_count <= 27). An already-open window keeps the setting it opened with.
int32_t shanjie_engine_set_vertical_expand(ShanjieEngine *engine, int32_t on, ShanjieOutput **out); // 0 or 1; returns a snapshot
// cross-orientation page turn (docs/spec/keys-and-composition.md §4.3): delta -1 (previous page) or 1 (next page), 2 otherwise
//   (state unchanged); 1 when engine or out is NULL. When no candidate window is open (including passive/entered prediction row),
//   state is unchanged and handled = 0. When a candidate window is open, turns the page according to the window's orientation,
//   expansion state and latched key scheme, and returns handled = 1.
int32_t shanjie_engine_page(ShanjieEngine *engine, int32_t delta, ShanjieOutput **out); // -1 or 1; returns a snapshot
// punctuation layout (docs/spec/keys-and-composition.md §8.1): set_punct_layout 0, 1, 2 or 3 (2 for 4+, state unchanged), default 0, like
//   set_candidate_vertical in its codes and its snapshot (handled 1, commit ""; nothing shown changes); 1 when engine or out is NULL. 0 is
//   Apple Zhuyin's punctuation keys. 1 is McBopomofo's, from its lexicon data/lexicon/bopomola-data.txt: ten cells differ and every other key
//   is as with 0. ' is U+3001 (0: U+2018), SHIFT+' U+FF1B (0: U+201C), \ U+FF3C (0: U+3001), and SHIFT+2 to SHIFT+8 are U+FF20 U+FF03 U+FF04
//   U+FF05 U+FE3F U+FF06 U+FF0A (0: no punctuation, rules 21 and 22). The added keys are rule 2 keys like the others (the unfinished syllable
//   goes, a window closes, the mark goes into the composition), an unshifted one only where it is no Zhuyin or tone key of the keyboard layout
//   (ETen's ' stays a Zhuyin key). Rules 1 and 1o, the ASCII state, an open English or digit run and the punctuation candidates are untouched.
//   2 is libchewing's, read only under key_scheme 2 (under 0 and 1 it is 0): Shift + the 21 symbol keys give U+FF5E, U+FF01, U+FF20, U+FF03, U+FF04, U+FF05, U+FE3F, U+FF06, U+FF0A, U+FF08, U+FF09, U+2014 (for -), U+FF0B,
//   U+300E, U+300F, U+FF5C, U+FF1A, U+FF1B (for '), U+FF0C, U+3002, U+FF1F (for ` 1 2 3 4 5 6 7 8 9 0 - = [ ] \ ; ' , . /), and the plain keys = [ ] \ ' give U+FF1D, U+300C, U+300D, U+FF3C, U+3001 (the plain backtick opens the symbol menu).
//   Down on a mark (and follow-up keys in Flypy/Pinyin backtick leader under layout 2) opens the list of libchewing's 55-row table (the first row whose marks include it), the typed mark first; a mark it has no row for, or a table installed with set_punctuation, lists as under 0.
//   3 is Pinyin/Shuangpin's, active only under layout 2 (Flypy/Shuangpin) or 3 (Pinyin) with key_scheme != 1 (on Zhuyin layouts it falls back to 0 under key_scheme 0 and to 2 under key_scheme 2):
//   Shift+,/. give 《/》 (U+300A/U+300B), Shift+6 gives …… (U+2026 x 2), Shift+- gives —— (U+2014 x 2), Shift+' gives ＂ (U+FF02), plain ' and \ both give 、 (U+3001; Pinyin composing ' stays syllable separator),
//   and Shift+2..5/7/8 give ＠＃＄％＆＊; partial half-width punctuation (`set_half_punct`) still outputs a single ASCII character when a bit is set.
//   The next key reads the value. Applies under key_scheme 0 (Mac) and 2 (Chewing); under key_scheme 1 (MS), rule 2m outputs half-width ASCII for all symbols. Call it after every engine creation, like set_candidate_vertical (the macOS shell does).
int32_t shanjie_engine_set_punct_layout(ShanjieEngine *engine, uint32_t layout, ShanjieOutput **out); // 0, 1, 2 or 3; returns a snapshot
#define SHANJIE_HALF_PUNCT_DEFAULT_MASK 0x006099FFu // default 14 keys when enabled (bits 0..8, 11, 12, 15, 21, 22)
#define SHANJIE_HALF_PUNCT_ALL_MASK     0x07FFFFFFu // all 27 non-Zhuyin symbol keys (bits 0..26)
// partial half-width punctuation (docs/spec/keys-and-composition.md §8.1): set_half_punct takes a 27-bit mask of
//   non-Zhuyin symbol keys that insert their half-width ASCII character into the composition as a punctuation unit (default 0, off):
//   bits 0..20 (SHIFT+keycap): 0 `(~), 1 1(!), 2 2(@), 3 3(#), 4 4($), 5 5(%), 6 6(^), 7 7(&), 8 8(*), 9 9((), 10 0()),
//     11 -(_), 12 =(+), 13 [({), 14 ](}), 15 \(|), 16 ;(:), 17 '("), 18 ,(<), 19 .(>), 20 /(?)
//   bits 21..26 (unshifted keycap, only where not a Zhuyin or tone key of the layout): 21 `, 22 = (ETen stays ㄦ), 23 [, 24 ], 25 \, 26 ' (ETen stays ㄘ)
//   Return codes and snapshot as shanjie_engine_set_punct_layout: 0 on success (handled 1, commit "", display unchanged;
//   the next key reads it), 1 when engine or out is NULL, 2 when any bit outside SHANJIE_HALF_PUNCT_ALL_MASK is set
//   (state unchanged, *out NULL), 4 internal error. Applies under key_scheme 0/2 (Mac/Chewing); under key_scheme 1 (MS), rule 2m handles the other 26 symbol keys as half-width ASCII directly (plain backtick opens the rule 2b leader above). Rules 1 and 1o and the ASCII state are untouched; Down on a unit
//   inserted by this mask under key_scheme 0/2 (and follow-up keys in the Flypy/Pinyin backtick leader when bit 21 is off) offers its half-width and full-width alternatives.
int32_t shanjie_engine_set_half_punct(ShanjieEngine *engine, uint32_t mask, ShanjieOutput **out); // 27-bit mask; returns a snapshot
// V3 (docs/spec/prediction.md §6): set_abbreviation 0 or 1 (2 otherwise, state unchanged), default 0, like
//   set_prediction in its codes and its snapshot (handled 1, commit "" unless turning it on ends an English run, below); 1 when engine or out is NULL. With 1 (and the
//   prediction row on and the cursor at the end of the composition) a zhuyin key whose column already holds a symbol or
//   comes before the last filled column of the unit opens a new unfinished unit instead of replacing or filling back (so
//   ㄋㄔ and ㄧㄍ are each two units in typing order); at the unit cap (10 units, or completed syllables plus units == 128)
//   with two or more units, a key that would open a new unit is eaten with no change. The prediction row mixes the
//   candidates of all kept cuts in typing order (up to 64; a 3-symbol toneless syllable between forced splits keeps only
//   unsplit and all-split cuts). With two or more units a tone key and space do nothing, Enter sends the
//   shown symbols, Esc drops all units (the composition, fixed words and cursor stay) and Backspace takes the last symbol.
//   Turning it off, or the prediction row off, while there are two or more units drops them all (as Esc) and returns
//   that state; with one unit nothing changes. Turning it on closes an open English window and ends an open English run
//   (see set_english) as a token; if that reaches the composition cap (128 units) the snapshot carries the committed text in `commit`.
//   No effect without a loaded model.
int32_t shanjie_engine_set_abbreviation(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot
// set_candidate_length_cap 0 or 1 (2 otherwise, state unchanged), default 0 at engine creation (docs/spec/prediction.md §3.3, §7);
//   1 when engine or out is NULL. With 1, each prediction query during composition skips candidates whose character count
//   exceeds the queried unit count (zero-unit queries after commit, digits or an English word, and the English-run
//   prediction row, are exempt). Under Flypy (layout 2), 1 suppresses multi-syllable completions longer than exact
//   (n + 1) trailing / n decoded spans and refreshes an active Flypy composition when prediction is on (keeping the
//   highlighted candidate selected if it remains). When the composition is non-empty and the prediction row is on,
//   recomputes the prediction row and returns the snapshot; when the composition is empty or the prediction row is
//   off, only remembers `on` without recomputing and returns the snapshot.
int32_t shanjie_engine_set_candidate_length_cap(ShanjieEngine *engine, uint32_t on, ShanjieOutput **out); // 0 or 1; returns a snapshot
// set_english 0 or 1 (2 otherwise, state unchanged), default 0 at engine creation, like set_abbreviation in its codes and its
//   snapshot (handled 1; commit "" except as noted for turning it off, below); 1 when engine or out is NULL.
//   Under Flypy (layout = 2), 1 enables in-composition Shift+<letter> English runs (`en_run`, official writings from
//   `data/english-extra.txt` / `data/lexicon/names-english.txt`, passive mixed-word and completion row on the open run
//   with `Tab`/`Shift+Tab`/`Down` entry and `Space`/`Enter`/`1`-`9` selection, `<UPPER><flypy>` `Space` split such as
//   `CPvi`+`Space`->`CP值`, and Backspace token reopening), `mixed-words.tsv` mixed-word decoding behind an English token
//   (or tinyLM left context), direct lowercase `mixed-words.tsv` matching (`MixedTable::match_flypy_raw`, e.g. `cpvi`->`CP值`,
//   `vegecpvi`->`這個CP值`), and raw-key English candidates on `FlySeg::Raw` / `english.tsv` / official-writing matches (plus
//   LM-scored valid-pair English promotion when `set_english_auto` is 1, and trailing raw-English / mixed / completion suffix
//   splitting after a decoded Chinese prefix) while leaving Zhuyin-only sub-features (reverts, digit layer, 4 English
//   sub-toggles) inactive; turning it off settles any open English run and refreshes open Flypy candidates. Under Standard Zhuyin (layout = 0) with the abbreviation composer off, the engine reverts to the raw keys the moment the
//   unfinished syllable cannot be what was meant (docs/spec/english-mixed.md §3): the unfinished Zhuyin goes and an English run (the
//   run of docs/spec/english-mixed.md §4.1, underlined by the output's english_run_utf16_start / english_run_utf16_len)
//   holds every key typed for that syllable, in the order typed and with the keys a later key replaced in its column (the key record,
//   31 keys at most), in the composition at the cursor. Once full, the next Zhuyin key or tone digit opens a 32-character
//   English run with the record and that key, except after explicit Esc recovery. Further letters and digits continue
//   verbatim in 32-character chunks, each with its own Chinese item if available. At the 128-unit limit the current
//   composition is committed; the shell must take commit even when a new preedit follows in the same output.
//   Three triggers: (a) a full record as above or a Zhuyin key over the symbol already in its
//   column (`o k` is `ok`; the switch set_english_overwrite), (b) a Zhuyin key in a column before one that is filled (`l s` is
//   `ls`; only with set_english_key_order 1 and set_english_reversal_guard 0, so not by default), (c) Space or a tone key that completes a syllable the lexicon lacks (`c u p` Space is
//   `cup`, `s 7` is `s7`; Space under set_english alone, a tone key under set_english_key_order), except when the adjacent-key rule
//   of set_fuzzy (bit 4; through the rows above and below Space is held as for bit 5), its one-symbol rule (bit 5: a tone key always, Space only when no column of the syllable was overwritten, so `line` stays English) or sandhi (set_tone3: Xˊ without a one-syllable entry whose Xˇ has one, ㄨㄛˊ; X˙ without one whose Xˇ has one, right after a
//   second-tone syllable; or X˙ without one, after any syllable of the composition, when one of X, Xˊ, Xˇ, Xˋ has one: ㄌㄧˋ ㄏㄞ˙) accepts the syllable.
//   Space also triggers (c) when overwrites leave only an initial whose only lexicon entry is the symbol itself.
//   The record must be all letters (`bearer`), or, with set_english_auto enabled and a model loaded, an exact
//   alphanumeric word in english.tsv (`b2b`). A single `r` Space still gives ㄐ. With the same table and model,
//   Down also offers a known single letter, or a known whole word split at an earlier tone (`mp3fs`) when the
//   last part reverted over a literal initial. Only choosing it replaces the Chinese and any intervening digits.
//   This excludes Zhuyin restored with Esc and syllables rejoined from the digit layer.
//   The digit row never reads such a syllable from digit keys: `5 0 6` stays 506 and `1 0 7` 107 whatever set_tone3 says. A word typed in column order whose one-tone syllable exists (`ai`, `ui`, `up`, `mp3` ...)
//   never reverts: the candidate list opened right after it adds its lower and upper case as its last two items, and choosing one
//   swaps that one syllable for an English token. A syllable that completes as Chinese after some key replaced another in its column
//   (set_english_overwrite 0: `s p e e c h` Space is ㄘㄣ) gets the same two items for every key typed (`speech`, `SPEECH`).
//   Keys on the run: letters, the Zhuyin keys that are not letters (1 2 5 8 9 0 , . ; / -), and a plain `'` right behind a letter (when not in
//   the ASCII or full-width state) go on it. Under settings where plain `'` types `、` (not in a verbatim/ASCII run): a trailing `'` becomes a
//   `、` unit when the run ends (token and `、` reach the 128-unit cap together); Shift+letter, a non-letter Zhuyin key, a tone key, or a keypad
//   key right behind a trailing `'` ends the run first (a tone key behind `、` that does not start a digit run stays ignored even if ending hit
//   the cap); a tone key (3 4 6 7) also splits a 1-key tail right behind `'` (`API'g4` -> `API、是`); and Space splits a 2-to-3-key first-tone
//   syllable in column order right behind `'` (`API'gj` Space -> `API、書`). Otherwise a tone key (3 4 6 7) splits the run when
//   it ends in two or more symbols, in column order, that the tone makes a syllable the lexicon has (`o k j i 3` is the English
//   `ok` and the syllable ㄨㄛˇ), else goes on it; Space ends it (the space is eaten) as one English token; Backspace takes one key; Esc
//   on a run a revert opened, typed on or not, puts the Zhuyin replay of its characters in its place (the keys typed again as Zhuyin with
//   English mixing off: completed syllables go in at the cursor, the rest is the unfinished syllable; `commit` holds what reaching the cap (128 units)
//   sent), and takes the whole run when it was opened another way or holds a character that is no Zhuyin or tone key; every other key
//   ends it first. A token
//   that Space made at once (trigger (c) at Space: `c u p` Space) is a finished token: Esc then does what it
//   does after any English token (clears the composition); Backspace takes one letter of it.
//   The one exception is the Space token of set_english_auto (below): Esc right after it puts the syllable back.
//   An English token is one unit like a punctuation mark in the composition (the arrow keys take it whole, the next word starts a new
//   sentence, it is learned under the neighbour key `^>_punct_en`). Its reading keeps the text as typed; what it shows and sends is the
//   text's writing (docs/spec/english-mixed.md §4.4): typed all lower case or with only its first letter upper case, a word of the built-in
//   table of official writings takes the table's line (`chatgpt`, `Chatgpt` -> `ChatGPT`), anything else stays as typed; a run typed in the
//   ASCII state stays as typed. The token of a run a revert opened keeps, as the last item of its writings list
//   (Down right after it), the Chinese item: the first lexicon entry of the syllable all the run's characters replay to, when they
//   replay to exactly one syllable and the lexicon has it. With the cursor at
//   the end, an English token and the syllables after it that the table `mixed-words.tsv` (in data_dir, optional: absent or bad,
//   nothing is added) has as one word (`cp` + ㄓˊ = `CP值`) put that word first in the candidate list Down or Space opens, which
//   then carries no prediction row items; choosing it puts one punctuation-kind token (not learned, removed whole) in place of the
//   token and the syllables (docs/spec/english-mixed.md §5.7). The same table, while set_english is 1: (1) the syllables
//   right behind an English token (or, with a small model that declares a left length loaded, at the composition's start behind the
//   1 to 16 ASCII letters or digits the left text ends with) that start with the reading of a row of that English part are, to the
//   decoder, one more word they can be: the row's Han part, scored as the best ordinary path over them plus a bonus. Typed alone it is
//   what shows, and the token shows the row's writing of the English part while the path shown takes it (`cp` + ㄓˊ shows `CP值`).
//   Nothing is fixed or learned: what is typed behind it is decoded with it, and the semantic correction keeps the word for the job
//   whose first path took it (docs/spec/decoder.md §4.7);
//   (2) a run that is upper-case letters typed with Shift and then Zhuyin keys splits at Space or a tone key into the token and the
//   syllable when the table has a row of those letters whose reading starts with that syllable (Shift+K `g j` Space is `K書`; one
//   symbol and a same-column replacement count; `Kevin` Space is as it was; an English word the core knows that such a split took
//   apart is an item of the window Down opens right behind the syllable, and choosing it puts the word back as one token)
//   (docs/spec/english-mixed.md §4.3); (3) while a run outside the ASCII state (opened by Shift or by a direct mixed-English revert) is letters only and set_prediction is 1, the output carries a
//   prediction row (candidates, candidate_selected -1, candidate_total; english_run_utf16_len stays > 0): for a Shift-opened run whose letters are all upper case, the writings of the table's
//   rows for the letters (but the rows whose fifth field is the mark `nopredict`), then (for both Shift-opened and reverted runs) the English words of english.tsv and the built-in lists that start
//   with the run's letters (but a word whose english.tsv E row carries the mark `nopredict`, in any of its writings); entered with TAB and chosen like any row item (docs/spec/prediction.md §3.5). A shell shows the row
//   instead of its hint for the open run, and the hint when the row is empty. Other keys of
//   docs/spec/english-mixed.md §4 stand:
//   - Backspace deletes English one letter at a time (docs/spec/english-mixed.md §5.3): with the cursor right after an English token (no unfinished
//     syllable, no run) it removes the token and opens a run with its text less the last letter (a one-letter token just goes; a writing the
//     table put there reopens from the text as typed, `ChatGPT` as `Chatgp`; any other text reopens as it stands and keeps its casing
//     when that run ends). Space
//     units and punctuation tokens still go whole.
//   - Shift+letter starts a run too (the unfinished syllable's key record, then the shifted letter; an open window closes, but one that opened
//     under key_scheme 1, vertical, eats the key and stays); the output
//     fields mark the run in preedit (0 and 0 otherwise). Without set_english the Shift rules (docs/spec/keys-and-composition.md §4.1 rules 13, 21, 22) are unchanged.
//   - With the cursor right after an English token or a space unit, no unfinished syllable and no window open, Space inserts
//     a half-width space as one unit (like a punctuation mark): the first Space after a run ends it, the second types a space.
//     With the cursor at 0 in front of one of them Space opens nothing; a space unit has no list at all (Down opens nothing).
//   - An English token or space unit that reaches the composition cap (128 units) sends the whole composition in `commit` of that
//     call's output (the key that did it, the pick, or the settings call), never in a later one.
//   Turning it off, like turning the abbreviation composer on, ends an open English run as a token (if it reaches the cap, `commit` holds the committed text).
//   Digits (docs/spec/english-mixed.md §7): with it on (standard layout, abbreviation composer off, a model and `digits.tsv` in the data
//   directory; the table is optional, without it nothing below happens) the keys 0-9 . / - type half-width digit-string tokens
//   into the composition: each key is scored as digit or Zhuyin from the text before it, a run keeps its last four keys unsettled,
//   and a Zhuyin key outside the alphabet, a tone key or Space settles the syllable when it wins. DOWN, ENTER and SHIFT+ENTER end
//   the run as the screen shows it (docs/spec/english-mixed.md §7.5: the keys shown as digits become tokens, the keys shown as Zhuyin stay an
//   unfinished syllable); every other key first turns the unsettled keys into digits. While an English run is open the digit layer does
//   not step in (the digit keys go on the run). Turning it off (or the abbreviation composer on) does that too; the snapshot's `commit` may carry
//   what reaching the composition cap (128 units) sent.
int32_t shanjie_engine_set_english(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot
// set_english_overwrite 0 or 1 (2 otherwise, state unchanged), default 1 at engine creation, like set_english in its codes and its
//   snapshot (handled 1, commit ""); 1 when engine or out is NULL (docs/spec/english-mixed.md §3). With 1 (and set_english(1)) a Zhuyin key
//   over the symbol already in its column reverts the unfinished syllable to the raw keys as an English run (trigger (a), see
//   set_english): `o k` is `ok`. With 0 the key replaces the symbol until the record fills. Nothing is open that the switch could close
//   (an English run is text), so the snapshot is the output before the call. Call it after every engine creation, like set_english.
int32_t shanjie_engine_set_english_overwrite(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot

// Display unfinished syllables as raw keys while English mixing is active (standard layout, abbreviation off).
// Default 0. Parsing and candidate selection are unchanged; Enter and reset(Commit) send what is shown. Backspace on the raw keys
// takes the last key shown: the unfinished syllable becomes the Zhuyin replay of the keys left, as typing only them would make it.
// A full record still shows all its keys. Esc-restored Zhuyin retains Zhuyin display, and Backspace there takes the last Zhuyin symbol
// (rule 11) (docs/spec/english-mixed.md §17).
// Returns a snapshot without committing or resetting composition. Codes as set_english_overwrite; invalid values leave state unchanged.
int32_t shanjie_engine_set_english_raw_preedit(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out);
// set_english_lower_first 0 or 1 (2 otherwise, state unchanged), default 0 at engine creation, codes as set_english_overwrite. With 1 (and set_english(1))
//   the letter of the SHIFT+letter that opens an English run is lower case, in preedit and in what is sent: SHIFT+B u g is `bug`. A run with another
//   upper-case letter keeps it (`API`), and the official writings (`GitHub`), the mixed words (`K` + reading), the ASCII state, CapsLock and every key that
//   opens no run are as with 0 (docs/spec/english-mixed.md §4.8). Returns a snapshot, the output before the call: a run already open keeps the
//   setting it opened with. Call it after every engine creation, like set_english.
int32_t shanjie_engine_set_english_lower_first(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out);
// set_english_official_case 0 or 1 (2 otherwise, state unchanged), default 1 at engine creation, codes as set_english_overwrite. With 1 an English word of
//   the core's table takes its official writing when typed in lower case or with only its first letter upper case: `chatgpt` is `ChatGPT`. With 0 it stays
//   as typed, in what is shown, listed and sent, in the standard layout and in Double Pinyin. What the keys are taken for (English, a mixed word, Zhuyin)
//   is the same either way, and so is the writing of a mixed word (docs/spec/english-mixed.md §4.9). Returns a snapshot (handled 1, commit ""). A token that
//   is there keeps its text; an open run's row and Double Pinyin's unconfirmed keys follow at once, and an open window whose items would change closes.
//   Call it after every engine creation, like set_english.
int32_t shanjie_engine_set_english_official_case(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out);
// set_english_keep_lower: the words that stay as typed although set_english_official_case is 1, in place of the list before; default none. utf8_words is len
//   bytes, not NUL-terminated and not kept: words of 1 to 32 ASCII letters (upper case counts as lower case) apart by line ends, commas, semicolons, spaces
//   or tabs, at most 500 different ones and 16384 bytes. len 0 is the empty list, and utf8_words may then be anything, NULL included. No comments and no
//   header: this is not the text of the settings' file. Checked in this order: 1 when engine or out is NULL, 1 when utf8_words is NULL with len > 0, 2 when len
//   is over 16384 or the text is anything else (the list stays as it was). Otherwise like set_english_official_case. The words are the user's own: they
//   are in no message, no output and no ShanjieShared, and are overwritten when replaced or freed (docs/spec/privacy.md §6.3); the caller does the same with
//   its copy. Call it after every engine creation: an engine made from a ShanjieShared starts without them.
int32_t shanjie_engine_set_english_keep_lower(ShanjieEngine *engine, const uint8_t *utf8_words, size_t len, ShanjieOutput **out);
// Read-only UTF-16 range, in the current preedit, of the unfinished Zhuyin syllable(s) as displayed: their symbols, or their
// raw keys with set_english_raw_preedit. A shell can count the range as one syllable however it is shown (the macOS browser
// first-syllable rule, docs/spec/prediction.md §9.2). Both outputs are 0 without unfinished Zhuyin (an open English run is excluded).
// Returns 1 for any NULL argument; non-NULL outputs are zeroed on error. No ownership transfer, decode or job invalidation.
int32_t shanjie_engine_unfinished_span(const ShanjieEngine *engine, uint32_t *start, uint32_t *len);

// fuzzy input (docs/spec/decoder.md §6): set_fuzzy flags are bits 0-3 the four sound pairs (ㄣ/ㄥ, ㄓ/ㄗ, ㄔ/ㄘ, ㄕ/ㄙ, in that order)
//   bit 4 the adjacent-key slips and bit 5 the one-symbol slips (docs/spec/decoder.md §6); any other bit returns 2 with the state unchanged. Default 0 at engine creation, and 0 changes
//   nothing. The codes and the snapshot (handled 1, commit "") are those of set_english; the composition is recomputed, so the
//   snapshot shows it. A sound pair also reads a word through one syllable replaced by the other of the pair (a lower score); the
//   rerank never chooses such a word: a stretch whose n-gram first has one is not reranked, the others offer the model only paths without one.
//   Bit 4, with a loaded model and the standard layout (it does nothing with the ETen layout), makes a tone key accept a syllable the
//   lexicon lacks when a key typed as a left or right neighbour in its keyboard row, or as one it touches in the row above or below
//   (scored a little lower; Space as for bit 5 below), would give a syllable it has; the composition
//   then shows the word read through that syllable. A syllable already accepted keeps decoding when bit 4 is turned off: with
//   bit 5 off that composition is read as before to its end, and only new ones are refused; with bit 5 on see below. The
//   candidate window lists such words after the exact ones; choosing one makes the span the word's lexicon reading. Bit 5, with a
//   loaded model and either layout, makes a tone key (and Space, unless it closes a syllable some column of which was overwritten
//   while typing, which stays English) accept a syllable the lexicon lacks when replacing one symbol of a lexicon syllable by another
//   of its column (initial, medial or final; the tone kept) would show it: ㄒㄧㄟˇ is read as ㄒㄧㄤˇ, ㄒㄧㄚˇ ... With both bit 4 and bit 5
//   the adjacent-key readings come first and rank above the one-symbol ones; the ETen layout reads bit 5 only, whatever bit 4 says.
//   A syllable bit 5 is on for and the lexicon lacks is never written to the learning file, with 48 also one that bit 4 accepted. Turning bit 5 off, or on without bit 4, or bit 4 off while bit 5 is on, first stores every
//   accepted syllable of the composition as the lexicon reading it shows as now, so the text stays but for a few syllables (decoder.md §6.4). Call it after
//   every engine creation, like set_english.
int32_t shanjie_engine_set_fuzzy(ShanjieEngine *engine, uint32_t flags, ShanjieOutput **out); // bits 0-5; returns a snapshot
// third-tone and colloquial sandhi, one switch (docs/spec/decoder.md §6.6, §8.7, docs/spec/keys-and-composition.md §3.2): set_tone3 0 or 1 (2 otherwise, state unchanged),
//   default 1 at engine creation; the codes and the snapshot (handled 1, commit "") are those of set_fuzzy, and the composition is recomputed.
//   With 1 and a loaded model, a second-tone syllable typed as said (ㄓㄚˊ ㄧㄢˇ) also reads the words whose lexicon reading has the third tone there
//   (眨眼), a little lower than an exact reading; the candidate window lists them after the exact ones and choosing one makes the span the word's lexicon
//   reading. A tone key also accepts Xˊ the lexicon has no one-syllable entry for when Xˇ has one (ㄨㄛˊ), and ˙X without one when Xˇ has one right after a
//   second tone (ㄒㄧㄤˊ ㄒㄧㄤ˙); they show the word read as Xˇ.
//   Colloquial sandhi on the same switch: a neutral syllable ˙X typed after another syllable also reads the multi-syllable words whose lexicon reading has
//   X, Xˊ, Xˇ or Xˋ there (ㄌㄧˋ ㄏㄞ˙ is 厲害, ㄓ ㄉㄠ˙ is 知道), lower than an exact reading, listed and chosen like the sandhi words above; a tone key
//   accepts ˙X the lexicon has no one-syllable entry for, after any syllable of the composition, when one of the four has one (alone it shows a
//   one-syllable word of theirs); and the lexicon's rows for the colloquial reading of reduplicated words (ㄖㄜˋ ㄊㄥ ㄊㄥ is 熱騰騰) are read.
//   With 0 the accepted syllables already in the composition are stored as Xˇ (the third-tone ones, and a neutral tail whose stored previous syllable
//   still has the second tone) or as the best-scoring of the four (every other neutral one), so the composition keeps a path; nothing reads the sandhi readings, and those rows are not read. Call it after every engine creation, like set_fuzzy.
int32_t shanjie_engine_set_tone3(ShanjieEngine *engine, uint32_t on, ShanjieOutput **out); // 0 or 1; returns a snapshot
// set_english_key_order 0 or 1 (2 otherwise, state unchanged), default 1 at engine creation (0 before docs/spec/english-mixed.md §3), like
//   set_english_overwrite in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL
//   (docs/spec/english-mixed.md §3.2). With 1 (and set_english(1)) a Zhuyin key in a column before one that holds a symbol of the
//   unfinished syllable reverts it to the raw keys as an English run (trigger (b), see set_english), unless set_english_reversal_guard is 1 (the default): `l s` is `ls`
//   with the guard 0; and a tone key
//   that completes a syllable the lexicon lacks does the same (trigger (c) on a tone key): `s 7` is `s7`. With 0 the symbol goes into
//   its column and the tone key does nothing for such a syllable, as it always did. An English run is text and stays, so the snapshot is the output
//   before the call. Call it after every engine creation, like set_english_overwrite.
int32_t shanjie_engine_set_english_key_order(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot
// set_english_reversal_guard 0 or 1 (2 otherwise, state unchanged), default 1 at engine creation, like set_english_key_order in its
//   codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL (docs/spec/english-mixed.md §3.2). With 1 a Zhuyin key
//   in a column before one that is filled goes into its column (Apple Zhuyin), so trigger (b) of set_english never fires, whatever
//   set_english_key_order says: `l s` Space is the Chinese ㄋㄠ, and a two-letter word only a reversal can type (`ls`, `mv`) needs 0
//   (or Shift). It does not touch trigger (a) (set_english_overwrite) or trigger (c) (Space; a tone key under set_english_key_order).
//   It also governs three rules that read a hurried syllable as typed in order (docs/spec/english-mixed.md §7.3, §7.4, §7.7, §4.2): the digit
//   layer reads digit-alphabet keys of a syllable typed out of order as that syllable (`. u 3` is 有, not `.以`; needs set_english(1) and
//   the digit table; not set_english_key_order), and a tone key pressed one place early that opened an English run by trigger (c)
//   (`q 6` is `q6`) turns back into Zhuyin at the next Zhuyin key when that makes a lexicon syllable (`q 6 8` is 爬; needs
//   set_english_key_order 1 too, which opens the run), and the Down list after digit tokens also offers the syllable of the last keys
//   put in column order (`0 1 4` at a sentence start: 辦). Call it after every engine creation, like set_english_key_order.
int32_t shanjie_engine_set_english_reversal_guard(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot
// set_digit_reorder_zhuyin_first 0 or 1 (2 otherwise, state unchanged), default 0 at engine creation, like set_english_reversal_guard
//   in its codes and its snapshot (handled 1, commit ""); 1 when engine or out is NULL (docs/spec/english-mixed.md §1.1, §7.3, §12).
//   With 1 (and set_english_reversal_guard 1, set_english 1, and digits.tsv + model loaded), whole-run (d == 0) column-reordered
//   closing digit-row syllables score with zero reorder penalty instead of RHO (RHO_RUN for two digit keys and a tone key; a run that
//   starts with `.` `/` `-` has RHO_SYM; all go to zero); numbers with leading digits (d >= 1) and late rejoin keep RHO. With 0 or 1, a
//   syllable of two digit keys and a tone key turns back into its digits when the keys right behind it prove to be digits
//   and the composition has room for them (docs/spec/english-mixed.md §7.4). The compound-word continuation (A5: a Han
//   prefix that forms a lexicon compound with the reversed syllable raises its model score) takes effect only with this switch on, so
//   with 0 (the default) A5 changes no digit decision (the Down-list item after digit tokens reads the last Han characters
//   before them either way, docs/spec/english-mixed.md §7.7). Call it after every engine creation when enabled.
int32_t shanjie_engine_set_digit_reorder_zhuyin_first(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot
// set_english_auto 0 or 1 (2 otherwise, state unchanged), default 1 at engine creation, like set_english_reversal_guard in its codes
//   and its snapshot (handled 1, commit ""); 1 when engine or out is NULL (docs/spec/english-mixed.md §16). With 1, set_english(1), a
//   model and the table english.tsv in the data folder (absent: nothing changes, no error), Space or a tone key that completes a
//   syllable the lexicon has is a decision point when a key of that syllable replaced another in its column, or went into a column
//   before a filled one under set_english_reversal_guard 1: the keys typed are scored as an English word (the table) against the
//   syllable (the model), and when English wins the key does exactly what trigger (c) of set_english does at that key: Space makes one
//   English token of every key typed, with the Chinese item as its list's last item (`s p e e c h` Space is `speech`); a tone key
//   opens the run with the tone digit on it. Esc right after such a Space token (no key that changes the state in between) takes
//   the token back and puts the syllable those keys are without this rule in its place, with the two English items at the end of its
//   list; after any other key, Esc clears the composition as after any token. With 0 every key is the key of the engine without the
//   comparison. A quality switch for measurements; the shell keeps the default. Under Flypy (layout = 2) with set_english(1), a loaded
//   model and english.tsv (`AutoTable`), 1 also enables LM-scored promotion of valid-pair English words (comparing `auto_table.lp_e`
//   against the Chinese LM path when no single lexicon word covers the entire buffer, subject to the high-frequency Chinese floor).
int32_t shanjie_engine_set_english_auto(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out); // 0 or 1; returns a snapshot
// set_ascii 0 or 1 (2 otherwise, state unchanged), default 0 at engine creation; the ASCII state of the shell's per-app Shift toggle
//   (docs/spec/keys-and-composition.md §9). Returns a snapshot like set_english (handled 1; `commit` may be non-empty when reaching the
//   composition cap, 128 units); 1 when engine or out is NULL. With 1, in order: an open candidate window or prediction row closes
//   without choosing; the digit run ends as the digit layer's boundary rule does; with set_english 1 the unfinished syllable's key record (every key in the order typed)
//   opens the English run, as Shift+letter does (`c` stays `c`), and with set_english 0 the unfinished syllable is dropped, as ESC drops it (there is
//   no key record); under key_scheme 1 it is dropped with set_english 1 too, as the Microsoft keys do and as rule 2n does, a digit run that shows only
//   an unfinished syllable included (Zhuyin layouts; Flypy is the same under every key_scheme); with no syllable the run opens with the first character. The state is available with the standard layout and the abbreviation
//   composer off, or with Flypy (layout = 2, regardless of abbreviation or set_english; with Flypy it confirms decoded
//   Chinese prefix and moves trailing raw keys into the verbatim ASCII run when set_english is 1 or drops them when 0,
//   keeps verbatim casing and half-width symbols, and ends any open run as a token on 0). With standard layout and
//   set_english 0 nothing else of English mixing applies: no revert, no digit layer, no Shift+letter run,
//   Backspace takes an English token whole and Space after one types no space. Where it is not available (the ETen layout, the Pinyin layout, or the standard abbreviation composer) 1 only records the
//   state: the composition is left untouched and the rules below do not apply (the shell sends the composition first, reset mode 2). From then
//   on a CHAR key without modifier bits whose ch is 0x21-0x7E is handled right after rule 1 (Caps Lock / Option / Command / Control
//   pass through; rule 1o does not apply in this state, the shell turns an Option key into the character without Option first), before the prediction row, the digit run, the English run and the window: a letter, digit or one of `,.;/-` goes
//   on the English run as it is (no lower case, no tone key, no punctuation or Zhuyin meaning, no revert or split, at most 32
//   characters a run, `1` is a character, never a pick); any other character settles the open run as a token (no space) and goes in
//   as its own half-width punctuation unit. Every other key keeps its rule (Space with an open run settles it as a token and types a
//   half-width space unit, and with no open run and the cursor right after a token unit types a space unit, so `Hi there` and `Hi! there`
//   both work; Shift+Space in a composition is that Space too, and never asks set_space_behavior. Only in the Zhuyin layouts (layout <= 1) with no run
//   open is it the full-width toggle instead: under key_scheme 2, and under key_scheme 1 while set_full_width_keys is on (with it off Shift+Space types the space); Down opens the writings list, Enter sends, Backspace deletes). With 0 an open run ends as a token (no space) and the usual rules return. An empty
//   composition only records the state. The state survives reset and commit. The shell calls it on activate, owner change and toggle.
int32_t shanjie_engine_set_ascii(ShanjieEngine *engine, uint32_t on, ShanjieOutput **out); // 0 or 1; returns a snapshot
// s3e (docs/spec/keys-and-composition.md §8.3): punctuation alternatives, UTF-8 lines
// "mark\talt\talt...", blank lines ignored, a repeated mark overrides; at most 64 KB / 1,000 lines.
// 2 on any invalid input, keeping the previous table (a built-in default until the first success).
int32_t shanjie_engine_set_punctuation(ShanjieEngine *engine, const char *table); // does not change the current display
// S4 (docs/spec/learning.md §1): learning from candidate-window re-picks. Every function returns 1
// when engine (or a required pointer) is NULL. None of them changes the current display, except that
// learning_clear and a forget may re-decode on the next key.
// set_left_context: copies the text before the insertion point: the raw text of the same line (after the last line break), at most
//   64 graphemes (docs/spec/semantic-rerank.md §5; terminal apps: only the trailing Han characters). The
//   shell calls it before a key that may start a composition (a character key with no modifier but Shift
//   while not composing), not before every key. What the core keeps from it: the last <= 2 consecutive Han
//   characters (the history word of the n-gram decoder and the key of learning, docs/spec/learning.md §2.1,
//   §6.1); the set of adjacent Han character pairs of its last 64 characters and one number, how many Unicode
//   scalar values those were (0-64): the decoder looks the pairs up (context recurrence, docs/spec/decoder.md
//   §4.6), and with 32 or more the rerank also weighs each candidate of the semantic correction's pool by them
//   (docs/spec/semantic-rerank.md §3.1.1; a rerank job carries only those weights and the order they give, never
//   the set; the text itself is not kept); and, for the small model and
//   the English table, only the declared left-context length of the small model (SJTL0005, SJTL0006 and SJTL0007), or else the
//   trailing English word. None of it is returned or written. NULL or "" means none. Not UTF-8: returns 2
//   and clears. Cleared by the core after every commit, reset, code 4 that resets the engine and rule 22 pass-through; at the
//   end of any call with an output that leaves the composition empty (Backspace of everything, Esc on a pending
//   symbol), except a text set since the previous key and one a candidate window open on an empty composition
//   still reads; and when a key arrives on an empty composition without a set_left_context since the previous
//   key (a composition that starts without a fresh text has none).
//   S2h: also the condition of the first word in the bigram model (its last 2 characters, else the last
//   one, whichever has bigram history; none: the sentence start).
int32_t shanjie_engine_set_left_context(ShanjieEngine *engine, const char *utf8);
// set_learning: 0 or 1 (2 otherwise). Default 0 at engine creation (fail-closed). 0 drops pending
//   learns; a span is learned only if the flag was 1 both when it was chosen and at commit. 0 while a
//   composition is open, or any key the engine handles while it is 0, also marks the composition: its commit learns
//   no new word and counts no use (docs/spec/learning.md §8.1). The mark goes when the composition is empty again
//   (commit, Esc, reset, or Backspace/Delete of everything).
int32_t shanjie_engine_set_learning(ShanjieEngine *engine, uint32_t enabled);
// set_learning_read: 0 or 1 (2 otherwise; 1 when engine is NULL). Default 1 at engine creation. Controls
//   whether decoding, candidate lists, prediction rows and rerank jobs read the in-memory learner; does not
//   change the current display, clear memory, or alter write paths. Calling it with the current value is a
//   no-op (keeps pending ShanjieRerankJob and ShanjiePredJob). Toggling (1 -> 0 or 0 -> 1) invalidates any
//   pending rerank job and drops/invalidates any pending prediction job (without catching up the owed row).
int32_t shanjie_engine_set_learning_read(ShanjieEngine *engine, uint32_t enabled);
// learning_open: dir is the learning directory (.../Application Support/shanjie on macOS; per-user app data
//   on Windows); created with owner-only permissions (0700 on Unix; protected TokenUser+SYSTEM DACL, Medium
//   NRNW integrity label and NotContentIndexed on Windows) if missing. A missing file starts empty; a corrupt
//   one is renamed learning.tsv.corrupt and starts empty (both 0). 1 when engine or dir is NULL; 2 when dir is
//   not UTF-8; 3 on I/O failure or a directory not owned by the user.
int32_t shanjie_engine_learning_open(ShanjieEngine *engine, const char *dir);
// Forgetting: KEY with COMMAND (bit3) and kind BACKSPACE (4) while candidates are open removes the
//   highlighted word's learned records for that reading (all contexts) and re-decodes; the output
//   shows the new composition with the candidates still open. When the forgotten word was in effect over that span
//   (exact or last-character level under its context), words the engine fixed (docs/spec/keys-and-composition.md §6.3: around a re-pick or a
//   prediction pick, or the pieces a Backspace left) over that span are freed and decode again; other fixed words stay.
//   (The pieces a Backspace or Delete left are also all freed by the next typed syllable, docs/spec/keys-and-composition.md §6.5.)
//   On a prediction-row item at the front of the window (docs/spec/prediction.md §5) the row is recomputed and the list
//   rebuilt without that word, the selection on the word if it is still listed, else on the first item; a rebuilt
//   list that is empty closes the window (as Esc). Without candidates the key passes through,
//   except while the V3 prediction row is entered: there it forgets the selected item the same way (and drops a
//   pending learn of it), recomputes the row, and the row stays entered with the selection on that word;
//   it never frees fixed words.
//   After a successful learning_open a forget ALWAYS rewrites the whole learning file, even when
//   memory held no record of the word (a record pruned on load can still be in the file); before any
//   successful learning_open it changes memory only. A failed rewrite sets status bit0.
//   A rewrite that drops much of what was learned at once, because it faded (docs/spec/learning.md §10.3), first keeps the file
//   as learning.tsv.prev, one copy; a forgotten word is taken out of that copy too, and learning_clear deletes it with the rest.
// learning_clear: drops memory, pending learns and the files (a missing file is success); 3 on failure.
//   Also 3 when no learning_open has succeeded on this engine (no file it could have deleted); memory
//   and pending learns are dropped anyway.
int32_t shanjie_engine_learning_clear(ShanjieEngine *engine);
// A single-character pick is learned, and a single-character record looked up, only under a full
//   context key made of exactly two Han characters (the last 2 Han characters before the word, taken
//   from the composition text before it AND the left context from set_left_context), or at sentence
//   start (no Han character before it) under "^>" plus the reading of the syllable right after it,
//   and also, when two more syllables follow, under "^>" plus the readings of those next two (the mid
//   key) and of the next three (the fine key; "$" as the third part when the composition ends after the
//   second; rule 10, below). With one Han character before the word, or at sentence start with nothing after
//   the word ("^>$") or English or a number after it, a single character is neither learned nor looked
//   up. With a NULL left context, or a
//   paused gate that makes the shell pass NULL, keys that follow two Han characters typed in the same
//   composition still teach (if learning is on) and look up. set_learning(0) stops teaching only; it
//   does not stop lookup (docs/spec/learning.md §5.3, §7.1).
// A word of 2+ characters picked with no Han character before it (context key "^") is learned, and
//   looked up, under the key "^>" plus the reading of the syllable right after the word ("^>$" when the
//   word ends the composition): it boosts the same word only where the next syllable is the same.
//   A single-character word at sentence start is learned and looked up under "^>" plus a syllable reading
//   too (rule 10, the coarse key), under the mid key of the next two syllables when both are syllables, and
//   under the fine key of the next three (or two and the end); never under "^>$" (nothing follows) or the
//   English / digit neighbour classes. English and digits stop every layer; punctuation stops only the mid and
//   fine keys (a mid or fine key is not recorded when a syllable it needs is English, a digit or punctuation, nor
//   is any longer key), while the coarse key "^>" plus the punctuation mark is recorded. Forgetting the word (Cmd+Backspace) removes all three keys.
//   How a rule 10 record acts (docs/spec/learning.md §7): with the semantic correction running for the
//   stretch the n-gram does not look at it (the candidates, their scores, the first path and the learning guard are
//   those of the decode without it); a second decode only finds the path that starts with the learned character and
//   puts it into the candidates, and a learning term is added to the candidates that start with it (if the
//   stretch uses only the longest layer it has a record under: the fine key: 4 * (b_i - b_0), both signs; else the mid key:
//   4 * max(b_i - b_0, 0); else the coarse key: 2 * max(b_i - b_0, 0), the last two only for a candidate the small
//   model scores above the first; b = w / (w + 1); the layers are never added); without the
//   semantic correction (it is off, or the small model is not loaded) the record has no effect on what is shown (it
//   is kept, and acts once the semantic correction is on).
//   A prediction-row pick is always stored under "^>$" (it is made at the end of the composition), and a
//   re-pick halves the displaced word under the keys it was shown under when it was picked (for a sentence-start
//   single character: the coarse, mid and fine keys of that moment) as well as under the keys at the commit.
//   The shell computes none of this; it only passes the left-context text (docs/spec/semantic-rerank.md §5).
// Learning happens only at a commit (Enter, a key the engine passes through after committing, the auto-commit at the 128th unit),
//   never on shanjie_engine_reset or Esc, and never for punctuation picks.
// New-word B (docs/spec/learning.md §8), no new function: at a learning commit, a run of 2-4 single Han
//   characters on the decoded path that holds a character re-picked in the candidate window (runs split at
//   punctuation, non-Han characters and a fixed table of function characters; not all numerals; not a word the
//   lexicon has under that reading, and no lexicon word under that reading scores above -6.5; the lexicon is the
//   one the engine loaded: base, overlays, the names layer and the loaded packs, at their file scores) is stored as a
//   new word, and so is each shorter piece of 2+ characters of it that holds a re-pick, is not all numerals and
//   whose reading has no lexicon word at all; one learning.tsv line each,
//   "#<TAB>reading<TAB>word<TAB>weight<TAB>day". Memory never holds more than 2,000 new words: learning one past
//   that drops the lowest weights at once. The file holds at most 2,000 "#" lines after a full rewrite; lines appended
//   since can pass that until the next full rewrite, and a load keeps at most 2,000 (lowest weights dropped). A new
//   word decodes on its reading in any context, is listed first among the candidates of its length, and is forgotten by COMMAND+BACKSPACE (which
//   also drops the pending re-picks overlapping that reading in the composition) and by learning_clear. A commit
//   with learning on that shows a new word adds to its weight and dates it today, at most once per local day; a
//   re-pick that changes the text shown over it halves it (choosing it back over the same span undoes that). Choosing a new word in the window teaches no context record. A fixed new word whose
//   record is gone is unfixed and decoded again, never an error. Older versions skip "#" lines at load.
// Writes: a learning commit appends only the records it changed; a full rewrite happens on a forget,
//   on the first write after learning_open or a clear, on the first write of each day, every 1,024
//   appended lines, after any failed append, and after a failed full rewrite or forget.
// learning_status: *flags bit0 = the last FULL REWRITE of the learning file failed (an append that
//   fails falls back to a full rewrite, so it counts only through that rewrite). Set by a failed full
//   rewrite; cleared only by a successful full rewrite or a successful learning_clear.
int32_t shanjie_engine_learning_status(ShanjieEngine *engine, uint32_t *flags);

// Words the user added by hand (docs/spec/user-words.md): a file of their own, userwords.tsv, beside the learning file. They decode and
//   take part in learning like words of the lexicon, in the standard and Eten layouts and in Double Pinyin; Pinyin does not read them. In
//   the window of the standard and Eten layouts they come before the other candidates of their length; where it opens with the items of the
//   prediction row, those that were learned stay in front of them. In Double Pinyin they stand by their score like all others.
//   set_learning_read(0) hides them too. None of these calls has an output or
//   changes the current display: a change shows at the next key. A code 4 resets nothing.
// Logging: the list, its readings, its words and its size are text of the user. Never log them.
#define SHANJIE_FULL 6
#define SHANJIE_UNAVAILABLE 7
#define SHANJIE_STALE 8
// user_words_open: dir as for learning_open, with the same permissions when it has to be made; the file is made by the first word that is
//   added. The two files do not depend on each other: whatever is wrong with one, open the other all the same. 0 words can be added;
//   7 the file can be neither read nor written (user_words_list says why); nothing on disk is lost then, and what is there stays as it is. A
//   file that is not a list of words is renamed userwords.tsv.corrupt, once, and the list starts empty (0); with such a file already
//   there, or when another program goes on changing it, it stays where it is (7). 1 when engine or dir is NULL; 2 when dir is not UTF-8. Calling it again opens the file again: the list from
//   before is not used any more then, also when this one is 7. When dir itself could not be used, user_word_add, user_word_remove,
//   user_words_discard and user_words_clear try it again, as here; keys and user_words_list never do.
int32_t shanjie_engine_user_words_open(ShanjieEngine *engine, const char *dir);
// One word. reading: its syllables with their tones, separated by one space, as user_word_remove takes it. flags bit0: its removal failed
//   part way; it is not used any more, and removing it again finishes the job.
typedef struct ShanjieUserWord {
  const char *reading;
  const char *word;
  uint32_t flags;
} ShanjieUserWord;
// A part of the list, and what holds for all of it.
//   version: changes with every change of the list, 0 when it is not open. Two pages with the same version belong together.
//   state: 0 user_words_open was not called, 1 words can be added, 2 not available. reason, with state 2 (else 0): 1 a link, a file with a
//     second name, or not a plain file; 2 it belongs to another account; 3 a later version wrote it; 4 it is broken, and an earlier
//     broken one is still kept; 5 reading or writing failed; 6 it broke while it was in use, or went on changing while it was opened.
//   total: words in the list. With state 2 it is not 0 when the file went wrong after it was read, whatever the reason: these are the words that
//     are still in use, in memory.
//   unreadable: lines of the file that are not used, because they are not words or come after the 5,000th; they are kept as they are.
//   has_corrupt: 1 when userwords.tsv.corrupt is there.
typedef struct ShanjieUserWords {
  uint64_t version;
  uint32_t state;
  uint32_t reason;
  uint32_t total;
  uint32_t unreadable;
  uint32_t has_corrupt;
  uint32_t count;               // of items
  const ShanjieUserWord *items; // NULL when count is 0
} ShanjieUserWords;
// user_words_list: limit (1 to 256, else 2) words from position offset on, the one added last first; none past the end. The words come from
//   memory; the disk is only asked whether userwords.tsv.corrupt is there. Answers 0 whatever the state is. *out is owned by the caller, stays
//   valid until user_words_free, and is freed exactly once. NULL on a code other than 0.
int32_t shanjie_engine_user_words_list(ShanjieEngine *engine, uint32_t offset, uint32_t limit, ShanjieUserWords **out);
// user_words_free: any thread. Zeroes the strings first. NULL does nothing.
void shanjie_user_words_free(ShanjieUserWords *words);
// user_word_add: 0 also when the word is there already (the file is not touched); 5 while learning is off, or was off for a part of the
//   open composition (before anything else is looked at, so the answer gives nothing away); 7 not available; 2 not 2 to 8 Han
//   characters, or not one syllable with its tone for each of them; 6 there are 5,000 words, or the file would pass 1 MiB; 3 it could not be
//   written, or another program kept changing the file: the word is not added.
int32_t shanjie_engine_user_word_add(ShanjieEngine *engine, const char *reading, const char *word);
// user_word_remove: also forgets what was learned about the word, in learning.tsv and learning.tsv.prev, first; so 3 leaves it in the list
//   with flags bit0, to be tried again. A longer learned word that has it inside goes as well, unless the lexicon or the list has that one. What is
//   still in the open composition is sent as shown, but not learned again. Works with learning off. 0 also when the word is not in the
//   list; 7 not available, and nothing is forgotten (3 when that shows only at the end, as what was learned is gone by then); 2 not 2 to 8
//   Han characters, or not the shape of one syllable with its tone for each of them. A syllable no word of the lexicon has is 2 for
//   user_word_add and not here: a word can be removed after its pack is gone. Without an open learning file (learning_open not called, or
//   failed) 0 says that the word is out of the list; what an earlier learning.tsv has about it is still on disk.
int32_t shanjie_engine_user_word_remove(ShanjieEngine *engine, const char *reading, const char *word);
// user_words_discard: deletes for good what cannot be read: bit0 of what the unreadable lines, bit1 userwords.tsv.corrupt (2 for 0 or
//   another bit). version is the one of the page the user was shown: 8 when the list has changed since, in userwords.tsv or by a call; nothing
//   is deleted then. It speaks for the list alone: userwords.tsv.corrupt is deleted as it is now, also when another one was put there since.
//   7 not available, also when userwords.tsv cannot be read any more since the page was shown; except that bit1 alone also works with
//   reason 4, and sets the broken file aside then. 3 on failure.
//   To try again what was not available, call it with version 0, which no list has, and what 1: 8 when words can be added again (list them
//   anew), 7 when not, and user_words_list has the reason of now.
int32_t shanjie_engine_user_words_discard(ShanjieEngine *engine, uint64_t version, uint32_t what);
// user_words_clear: deletes all words and the files, also with a file that is not available. What was learned about the words stays (learning_clear is for that).
//   7 when user_words_open was not called or the directory still cannot be used; 3 when a file could not be deleted (every one is tried).
int32_t shanjie_engine_user_words_clear(ShanjieEngine *engine);

// S7c-2a (docs/spec/semantic-rerank.md §6): the small character model reranks the n-gram's first 8 candidates of each free
//   stretch of the composition, off the key path. Every change of the composition may leave a rerank job; the shell takes it,
//   runs it on another thread, and applies it back on the engine's thread. The composition shows the n-gram result first and may
//   change once when the result applies. Only a change that re-decodes the composition makes the result stale (apply drops it):
//   a completed syllable, a deletion, a candidate or prediction pick, punctuation (it does not commit: it enters the composition,
//   re-decodes and leaves a new job), a learning forget, and the settings that change decoding (profile, demote, rerank, rerank
//   level, a new model, learning open / clear, toggling set_learning_read; set_learning never makes the job stale: it does not change decoding, S7c-2b). Keys that do not re-decode (cursor moves, unfinished zhuyin symbols, entering the
//   prediction row, pass-through keys) keep the job valid. A key or pick that decodes a free stretch longer than the window W (the small
//   model's context minus 3 characters, 61 without a model; rerank on or off) first freezes its head down to W - 16 characters as
//   frozen words (docs/spec/keys-and-composition.md §5.3), then decodes again: its output and its job are those after the freeze. Commits (ENTER, the auto-commit at the 128th unit, reset) send what is
//   shown; a job not yet applied is dropped. When the n-gram's first choice of a stretch holds a word added by hand (a `manual`
//   row of overlay-add.tsv) the rerank only changes it to a candidate that still holds that word on the same syllables
//   (docs/spec/decoder.md §7).
// Logging: a job and its result hold candidate text. Never log them, their pointers, or the .sjtl path (the rules at the top).
#define SHANJIE_NO_CHANGE 5
typedef struct ShanjieRerankJob ShanjieRerankJob;
// load_tinylm: the .sjtl for the loaded n-gram model. Call it after shanjie_engine_load_lm (a successful load_lm drops the small
//   model: the .sjtl names the n-gram model's hash). 3 when the file cannot be read, is not a regular file, is over 64 MiB or
//   malformed, when no n-gram model is loaded, when the .sjtl was tuned with another n-gram model, or when the Kneser-Ney side
//   file state differs from the one it records (a version 4 .sjtl records the SHA-256 of the kn.sjkn it was tuned with, all
//   zero for none; versions 1 to 3 count as none; the loaded kn.sjkn, or none, must match all 32 bytes; docs/spec/models.md §6.2
//   docs/spec/semantic-rerank.md §2.3) (a pairing check only, not an integrity check of the .sjtl); the engine keeps its previous model (or none) and
//   the n-gram keeps working. 1 for a NULL engine or path, 2 for a path that is not UTF-8. Does not change the rerank setting
//   (set_rerank) or the current display. Memory first (the engine's load mode, below): the file is validated via a temporary read-only
//   mapping (`TempMapped`), then unmapped and read via positioned `BlockFile` direct I/O bypassing `BlockCache` (0 persistent VMA;
//   docs/spec/models.md §2.2). Speed first: the mapping the checks read is kept for the model's life (docs/spec/c-abi.md §5.6). Either way, while the
//   small model lives (this engine, and any ShanjieShared or engine built from it, and any rerank or prediction job not yet freed)
//   it must not be truncated or rewritten in place. On Unix replace it by a rename on the same file system; on Windows the open
//   handle (FILE_SHARE_READ) refuses a rename over the file, so replace it only after all of them are freed
//   (docs/spec/windows-tip.md). Nothing is written to disk; weight slices stream into a bounded reusable `WeightScratchSlot`
//   (docs/spec/semantic-rerank.md §2.4).
int32_t shanjie_engine_load_tinylm(ShanjieEngine *engine, const char *path);
// load_colloquial: the colloquial table (colloquial.sjlm, docs/spec/semantic-rerank.md §4), validated through a temporary
//   read-only mapping (`TempMapped`) then unmapped and read via `BlockFile` + the shared 4 KiB `BlockCache`
//   (docs/spec/decoder.md §3.5): while an engine has it loaded it must not be truncated or rewritten in place (replace by rename on Unix, after
//   release on Windows).
//   The engine takes the word sets of its k term
//   from the lexicon it was created with (built from bopomola-data.txt, overlay-add.tsv and the pack rows it was created with; those files are not read
//   again). May be
//   called before or after load_lm and load_tinylm (the table does not depend on them). The term applies per job, only with the chat
//   profile, at any of the three rerank strengths (each with its own alpha, tau and delta: docs/spec/semantic-rerank.md §4.4) and a small
//   model whose SHA-256 is the one the term was measured with; in every other case the jobs are those of an engine without the table. Loading also turns the
//   first-word estimate on (docs/spec/semantic-rerank.md §4): a first word the table has no sentence-start bigram for is scored by the table's unigram
//   estimate, not by the sentence-start back-off. 3 when colloquial.sjlm cannot be read or is malformed, or the engine has no lexicon folder
//   (the engine keeps its previous table, or none); 1 for a NULL engine or path; 2 for a path that is not UTF-8. Drops the pending rerank job. Never log the path.
int32_t shanjie_engine_load_colloquial(ShanjieEngine *engine, const char *path);
// set_rerank 0 or 1 (2 otherwise, state unchanged), default 0 at engine creation (S7c-2c), like set_demote in its codes and its
//   snapshot (handled 1, commit ""): it recomputes the composition, so turning it off shows the n-gram result at once; 1 when engine or
//   out is NULL. Call it after every engine creation, like set_candidate_vertical. With 0, or without a small model, or with
//   set_demote 0 (alpha and tau hold only with the table on), no job is ever made.
int32_t shanjie_engine_set_rerank(ShanjieEngine *engine, uint32_t enabled, ShanjieOutput **out);
// Rerank strength (docs/spec/semantic-rerank.md §7): set_rerank_level 0 conservative, 1 standard (default at engine
//   creation), 2 aggressive: which of the small model's (alpha, tau, delta) the jobs use. Codes and snapshot like set_profile
//   (handled 1, commit ""): 1 when engine or out is NULL, 2 for a level above 2 (state unchanged, the job of the last change
//   stays valid), 4 internal (the engine is reset in discard mode, the new level kept). It makes a job taken before stale; a job
//   keeps the values of the level it was made with. Without a small model the level is remembered and 0 returned; with a
//   version 1 or 2 .sjtl (only the standard set) any level is remembered, 0 returned, and the standard set used.
//   load_tinylm and load_lm keep the level. The shell sends its stored level after every engine creation, after load_tinylm.
int32_t shanjie_engine_set_rerank_level(ShanjieEngine *engine, uint32_t level, ShanjieOutput **out);
// rerank_levels: *levels is a bit mask of the levels the loaded small model offers (bit0 conservative, bit1 standard, bit2
//   aggressive): 0 without a small model, 2 for a version 1 or 2 .sjtl, 7 for a version 3 or 4 .sjtl (always 7, even when a level's
//   values equal the standard ones, and whatever the profile). 0 success; 1 when engine or levels is NULL (*levels untouched);
//   4 internal (nothing is reset: it changes nothing). Changes nothing.
int32_t shanjie_engine_rerank_levels(ShanjieEngine *engine, uint32_t *levels);
// Rerank threads (docs/spec/semantic-rerank.md §2.4): set_rerank_threads 1 (default at engine creation) or 4: how many threads the small
//   model's not-transposed int8 products of this engine's jobs use on the portable path (rows split in 4 over a resident pool of 3 worker
//   threads plus the thread running shanjie_rerank_run; the results are bit for bit those of one thread). 4 starts the process's one pool
//   now if it is not running; 4 is returned when its threads cannot be started, and the engine stays at 1. 2 for any other value (state
//   unchanged); 1 when engine is NULL. A job taken before keeps the value it was made with. Changes no decoding and no output, so no code
//   resets anything. Default 1: only a shell that wants it calls this (the Linux shell, on 4 or more CPUs; docs/spec/linux.md); Apple
//   builds run the products on Accelerate, where the pool stays idle. The pool's threads are never joined; a fork after the pool is
//   running leaves the child without them (a product there would wait forever).
int32_t shanjie_engine_set_rerank_threads(ShanjieEngine *engine, uint32_t threads);
// rerank_threads: *threads is the value in force, 1 or 4. 0 success; 1 when engine or threads is NULL (*threads untouched);
//   4 internal (nothing is reset: it changes nothing).
int32_t shanjie_engine_rerank_threads(ShanjieEngine *engine, uint32_t *threads);
// rerank_take: hands out the job of the last change, once; 0 with *job NULL when there is none. 1 when engine or job is NULL
//   (*job is set to NULL first whenever job is non-NULL); 4 internal (the engine is reset in discard mode, *job NULL).
//   Every job handed out must be freed exactly once with shanjie_rerank_free.
int32_t shanjie_engine_rerank_take(ShanjieEngine *engine, ShanjieRerankJob **job);
// rerank_run: computes the result and keeps it in the job. Callable on any thread; it needs no engine and the job does not
//   borrow one, so it may run (or be freed) after shanjie_engine_free. It cannot be cancelled: a newer key only makes the
//   result stale. 0 success, 1 job NULL, 4 caught panic: no engine is touched (the composition is unchanged) and no result
//   is kept, not even an earlier run's (a later apply returns SHANJIE_NO_CHANGE).
int32_t shanjie_rerank_run(ShanjieRerankJob *job);
// rerank_apply: on the engine's thread, after run returned. Takes the job's result: 0 and a snapshot (handled 1, commit "")
//   when the composition changed; SHANJIE_NO_CHANGE with *out NULL when there is no result (not run, or run returned 4), the
//   result is stale, the composition no longer holds the words the job was made from, the candidate window is open, the
//   prediction row is entered, every stretch kept its first candidate, or the job was applied before (a second apply of the
//   same job never changes anything). The prediction row in the snapshot is recomputed only if one was showing. Does not free
//   the job. 1 when engine, job or out is NULL (*out NULL); 4 internal (the engine is reset in discard mode, *out NULL).
int32_t shanjie_engine_rerank_apply(ShanjieEngine *engine, ShanjieRerankJob *job, ShanjieOutput **out);
// rerank_free(NULL) does nothing. Like run, it may be called on any thread, once run has returned (never while run is running on
//   the same job). Undefined behaviour: freeing a job twice, run or apply after free, freeing a pointer rerank_take did not hand
//   out, and using one job from two threads at once (apply or free while run is still running).
void    shanjie_rerank_free(ShanjieRerankJob *job);

// The prediction row off the key path (docs/spec/prediction.md §12), in the shape of the rerank group above: a plan on the key path, the
//   queries on any thread, the result applied back on the engine's thread. Opt-in per engine; off (the default) nothing here is used and the row is
//   computed inside the key, the pick and the rerank apply, as before.
typedef struct ShanjiePredJob ShanjiePredJob;
// set_pred_async: on 1 shanjie_engine_key, shanjie_engine_pick and shanjie_engine_rerank_apply plan the row and leave it to a job: the output of
//   that call carries an empty row (candidate_count 0, as when there is none) and the row is OWED until the job is applied. 0 (the default) computes
//   it inside the call. 2 for any other value (state unchanged), 1 when engine is NULL. Changes nothing the row has now (no output): a row that is
//   owed stays owed and a job already taken stays valid, whichever way the setting is turned.
int32_t shanjie_engine_set_pred_async(ShanjieEngine *engine, uint32_t on);
// set_pred_model: on 1 a row planned for a job (set_pred_async 1) may be ordered by the small model inside shanjie_pred_run (docs/spec/prediction.md
//   §3.3 step 8); 0 (the default) leaves it as step 7 made it. 2 for any other value (state unchanged), 1 when engine is NULL. Read when a row is
//   planned (no output).
int32_t shanjie_engine_set_pred_model(ShanjieEngine *engine, uint32_t on);
// pred_take: hands out the job of the last plan, once; 0 with *job NULL when there is none (nothing was planned, the row needed no query, the job
//   was taken, or the row was cleared, computed or planned again since). 1 when engine or job is NULL (*job is set to NULL first whenever job is
//   non-NULL); 4 internal (the engine is reset in discard mode, *job NULL). Every job handed out must be freed exactly once with shanjie_pred_free.
int32_t shanjie_engine_pred_take(ShanjieEngine *engine, ShanjiePredJob **job);
// pred_run: the queries of the job; keeps the result in the job. Callable on any thread; it needs no engine and the job does not borrow one, so it
//   may run (or be freed) after shanjie_engine_free. It cannot be cancelled. 0 success, 1 job NULL, 4 caught panic: no engine is touched and no result
//   is kept, not even an earlier run's (a later apply returns SHANJIE_NO_CHANGE).
int32_t shanjie_pred_run(ShanjiePredJob *job);
// pred_apply: on the engine's thread, after run returned. Takes the job's result: 0 and a snapshot (handled 1, commit "") that carries the row,
//   when the row was still owed for this job. SHANJIE_NO_CHANGE with *out NULL (nothing changes) when there is no result (not run, or run returned
//   4), or the row is no longer owed for this job: something it reads changed, a key or setting needed the row and computed it, it was cleared or
//   planned again, or this job was applied before (a second apply of the same job never changes anything). The shell then draws nothing for it:
//   what is on screen is decided by the output of the call that made it stale. Does not free the job. 1 when engine, job or out is NULL (*out NULL); 4
//   internal (the engine is reset in discard mode, *out NULL).
int32_t shanjie_engine_pred_apply(ShanjieEngine *engine, ShanjiePredJob *job, ShanjieOutput **out);
// pred_free(NULL) does nothing. Like run, it may be called on any thread, once run has returned (never while run is running on the same job).
//   Undefined behaviour: freeing a job twice, run or apply after free, freeing a pointer pred_take did not hand out, and using one job from two
//   threads at once.
void    shanjie_pred_free(ShanjiePredJob *job);
// pred_pending: *pending is 1 while the row is owed (planned, and neither applied, computed by a key, pick or setting that needed it, nor cleared), else 0.
//   Reads only: 0 success, 1 engine or pending NULL, 4 caught panic (nothing is reset). The shell reads it after a call whose output took no new job, to
//   tell "the row I am waiting for is still coming" (1) from "there is no row coming" (0).
int32_t shanjie_engine_pred_pending(ShanjieEngine *engine, uint32_t *pending);
// pred_catch_ups (diagnostics): *count is how many times a key, a pick or a setting computed an owed row itself since the engine was made: the price of the
//   next call arriving before the job was applied. Reads only; codes like pred_pending.
int32_t shanjie_engine_pred_catch_ups(ShanjieEngine *engine, uint64_t *count);
// Owed rows and what reads them: every key that gets past the keys of an entered row (Tab entering the row, Down and Space opening the window with the row's items first,
//   a key that does nothing and so gives the row back, any key that changes the composition) and shanjie_engine_pick with the window closed compute an owed row first, from
//   the state the last call left, then go on as without set_pred_async; the job in hand is then stale. So do the settings that change what the row reads while keeping the
//   row (set_english, set_abbreviation, set_candidate_length_cap, set_left_context, learning_open / clear, set_today, load_lm, load_tinylm, ...). Pass-through keys (rule 1
//   modifiers, Page Up and Down outside a vertical window) and the keys the engine eats (rule 1o) leave it owed. Every call that clears the row (set_prediction, set_profile,
//   set_demote, set_rerank, set_fuzzy, a commit, ...) ends it. The row's content and learning are those of the synchronous mode, and so is its order without
//   set_pred_model and for a row a catch-up computes; with set_pred_model a job may order the row's unlearned items by the small model (docs/spec/prediction.md §3.3 step 8).
// Logging: a job and its result hold typed text. Never log them or their pointers (the rules at the top).

// Parts shared between engines (docs/spec/c-abi.md §5.4): a pack switch builds a new engine without reading the model files or building the
//   always-on lexicon again.
//   A ShanjieShared owns only data: the loaded n-gram model (the .sjlm file, optional .sjli index, classes.sjc, kn.sjkn and the
//   two trigram tables inside it are BlockFile handles read through the shared 4 KiB BlockCache in memory-first mode, kept mappings in
//   speed-first mode), the small model (its .sjtl is
//   a BlockFile handle read via positioned direct I/O bypassing BlockCache in memory-first mode, its kept mapping in speed-first mode: the
//   same no-rewrite-in-place rule as load_tinylm), the colloquial table (its .sjlm file is
//   a BlockFile handle read through BlockCache, a kept mapping in speed-first mode), the digit table,
//   the English follower table and the reading table when it can be reused (no enabled pack of
//   either engine changes what it reads: no one-syllable reading, no one-character word of the always-on lexicon), the bytes of load-derived.sjld that it checked, when there is one, the always-on lexicon (base, overlay, sandhi and names rows; no pack row; when
//   loaded from lexicon-core.sjlx its bytes are a BlockFile handle read through BlockCache in memory-first mode, the file kept mapped in
//   speed-first mode) and its
//   capped entries with their part of the prediction index (predidx-core.sjpi, read as the n-gram files are) and of the legal tails, plus the data folder's path. No user input is in it (no left context, composition,
//   candidates or choice memory). It borrows nothing from the engine, so it stays valid after the engine is freed, and it never changes.
//   The path is never written to a log.
typedef struct ShanjieShared ShanjieShared;
// share: on the engine's own thread; copies the references to the shareable parts, reads no file. 1 when engine or out is NULL;
//   3 when the engine has no n-gram model loaded (nothing to share); *out is NULL on any non-zero code. Every handle it returns must be
//   freed exactly once with shanjie_shared_free; one handle may serve several shanjie_engine_new_shared calls, one call at a time.
int32_t shanjie_engine_share(ShanjieEngine *engine, ShanjieShared **out);
// new_shared: callable on any thread. Equal to shanjie_engine_new_packs (the data folder is the source engine's) followed by
//   shanjie_engine_load_lm, shanjie_engine_load_tinylm and shanjie_engine_load_colloquial, with the parts of shared used instead of
//   reading them: only the packs' layer over the shared always-on lexicon is built (the layer, its capped entries, its part of the
//   prediction index and of the digit tables), and the small table of the one-syllable entries, which covers both (docs/spec/decoder.md §5).
//   It reads the enabled pack files (whole, into one temporary text that is freed before the
//   engine is returned; the layer keeps what the cap and the colloquial term need of its rows, not the text), demote.tsv,
//   variant-order.tsv, rerank-protect.tsv, std-exempt.tsv, mixed-words.tsv, (when it is there) word-boost.tsv and, for each enabled pack, its
//   word-boost table packs_dir/<pack>-boost.tsv when it and the pack's -add.tsv are there (read again at every call and merged with word-boost.tsv's table; a table
//   of a pack that is off is not read, and the shared parts hold word-boost.tsv's table alone) and its protect table packs_dir/<pack>-protect.tsv
//   when it and the pack's -add.tsv are there (a bad row returns 3). It does not read
//   bopomola-data.txt, overlay-add.tsv, sandhi-add.tsv or names-add.tsv (a change to them after share is not seen), except bopomola-data.txt
//   when the reading table cannot be reused and is built again (line by line), and bopomola-data.txt, overlay-add.tsv and names-add.tsv
//   (line by line) when word-boost.tsv no longer holds the bytes the source engine read, to check its rows against them again (a pack's boost
//   table is checked against bopomola-data.txt and overlay-add.tsv, line by line, at every call). None of these texts is read for a table, reading or
//   boost, that the load-derived.sjld the source engine loaded has; this call does not open that file. The prediction index, the digit and word tables are built again for the layer. Every step must
//   succeed: any failure returns non-zero with *out NULL and no engine (never one without a model). Codes as shanjie_engine_new_packs:
//   1 shared or out NULL (or packs_dir NULL with a non-zero mask); 2 layout or packs out of range, or packs_dir not UTF-8; 3 a
//   file cannot be read or parsed; 4 internal. The new engine is in the state new_packs plus the three load calls leave: default
//   settings, no choice memory file open; the shell sends every setting again. It keeps the source engine's load mode (below), not the
//   process-wide one: changing the mode always means a full shanjie_engine_new_packs.
int32_t shanjie_engine_new_shared(const ShanjieShared *shared, uint32_t layout, const char *packs_dir, uint32_t packs, ShanjieEngine **out);
// shared_free(NULL) does nothing. Call it only after every shanjie_engine_new_shared that uses the handle has returned. Undefined
//   behaviour (nothing checks): releasing a handle while a new_shared that uses it is running, releasing it twice, using it after it
//   is released, and releasing a pointer shanjie_engine_share did not hand out.
void    shanjie_shared_free(ShanjieShared *shared);

// Load mode (docs/spec/c-abi.md §5.6, MEM-MODE-SWITCH-1, SPEEDFIRST-FULLMAP): how an engine reads its ten large bundled files,
//   lexicon-core.sjlx, tinylm.sjtl, bigram.sjlm, bigram.sjli, classes.sjc, kn.sjkn, trigram.sjt3, trigram-chat.sjt3, colloquial.sjlm and
//   predidx-core.sjpi. SHANJIE_ASSET_MEMORY_FIRST reads them on demand into small reusable buffers (the 4 KiB BlockCache); SHANJIE_ASSET_SPEED_FIRST
//   keeps each mapped for the engine's life (checked on that mapping as memory first checks it), including the other profile's trigram
//   table when a profile switch opens it. Both give the same scores. The mode belongs to the engine: shanjie_engine_new and shanjie_engine_new_packs
//   read the process-wide value once, when they create it, and every later shanjie_engine_load_* of that engine uses it; changing the
//   process-wide value afterwards does not touch engines that exist. shanjie_engine_new_shared keeps its source's mode.
//   Shell rule (every platform): wherever the shell decides between a rebuild and new_shared (a pack or setting change, the end of a
//   composition with deferred work), it compares shanjie_engine_asset_mode(current engine) with its setting; when they differ it calls
//   shanjie_set_asset_mode(setting) and builds the whole engine again with new_packs and the load calls, never new_shared. The old engine
//   keeps serving until the new one is ready; the engine is not replaced in the middle of a composition.
#define SHANJIE_ASSET_MEMORY_FIRST 0u
#define SHANJIE_ASSET_SPEED_FIRST  1u
// set_asset_mode: any thread. 0 on success; 2 for a value other than 0 and 1, and for 1 on iOS (the keyboard extension stays memory
//   first), the value unchanged. The value starts at 0 in every process, whatever the shell's product default is.
int32_t  shanjie_set_asset_mode(uint32_t mode);
// asset_mode: any thread. The value set_asset_mode last set (0 at start).
uint32_t shanjie_asset_mode(void);
// engine_asset_mode: the mode engine was created with; 0 for NULL. Same thread rule as the other engine calls (the top of this file).
uint32_t shanjie_engine_asset_mode(const ShanjieEngine *engine);

// Double Pinyin scheme selection and custom import (docs/spec/c-abi.md §4.2, docs/spec/keys-and-composition.md §2.3):
//   layout = 2 defaults to built-in Microsoft Double Pinyin (scheme_id = 0). Built-in scheme_id = 1 selects GB/T 34947-2017.
//   Custom scheme bytes (1..=65536 bytes, checked strictly after the NULL check and before dereferencing `data`;
//   when entering parsing with non-NULL `data` and `1 <= len <= 65536`, `data` must point to a valid, contiguous,
//   readable buffer of at least `len` bytes that is not mutated during the call; NULL or out-of-range `len` return
//   codes 1 / 2 without dereferencing `data`) are auto-detected without fallback among:
//   (1) vChewing Dualpin Config JSON, (2) Shanjie Native JSON ("shanjie.shuangpin.v1"), (3) Fcitx5 libime INI, and
//   (4) Rime double_pinyin_*.schema.yaml (restricted YAML subset + Thompson NFA / PikeVM).
//   No file paths enter core; platforms read bounded bytes in their own hardened layer and pass `(data, len)`.
//   No metadata strings from custom files are retained in core or logged (R2).
#define SHANJIE_SHUANGPIN_MICROSOFT 0u
#define SHANJIE_SHUANGPIN_GB        1u
#define SHANJIE_SHUANGPIN_MAX_BYTES 65536u
// shuangpin_validate: stateless validation (callable on any thread without an engine handle).
//   0 valid; 1 data == NULL (checked before len); 2 len == 0, len > 65536, or invalid scheme; 4 internal error.
int32_t shanjie_shuangpin_validate(const uint8_t *data, size_t len);
// engine_set_shuangpin_scheme: switches to a built-in scheme (0 Microsoft, 1 GB/T 34947-2017). Clears composition, cache,
//   and invalidates pending RerankJob/PredJob on success, returning a cleared snapshot (handled 1, commit "").
//   Per-engine FirstKeyBodies is rebuilt immediately only when layout == 2 or a FirstKeyBodies table already exists;
//   otherwise (e.g. a newly created layout 0 engine), a valid switch still returns 0 and defers building until first Flypy lookup.
//   1 engine or out NULL (*out set to NULL first whenever out != NULL); 2 scheme_id > 1 (state unchanged, *out NULL);
//   4 internal error (engine reset in discard mode, *out NULL).
int32_t shanjie_engine_set_shuangpin_scheme(ShanjieEngine *engine, uint32_t scheme_id, ShanjieOutput **out);
// engine_set_shuangpin_custom: validates `(data, len)` (1..=65536 bytes) and atomically switches to the compiled scheme,
//   clearing composition / invalidating pending async jobs (rebuilding per-engine FirstKeyBodies immediately only when
//   layout == 2 or a FirstKeyBodies table already exists, otherwise deferring until first Flypy lookup).
//   1 engine, data or out NULL (*out set to NULL first whenever out != NULL); 2 invalid length or scheme (state unchanged, *out NULL);
//   4 internal error (engine reset in discard mode, *out NULL).
int32_t shanjie_engine_set_shuangpin_custom(ShanjieEngine *engine, const uint8_t *data, size_t len, ShanjieOutput **out);

// engine_set_layout (docs/spec/c-abi.md §4.2): switches the keyboard layout (0..=3, the codes of engine_new) of an engine in place; no other engine
//   is built and no file is read. The layout the engine has already: 0, nothing changes, and *out is the current snapshot, composition included.
//   Another one: 0, the composition is dropped, not committed (call engine_reset first to send it), candidates and prediction row close, pending
//   RerankJob/PredJob are void (their apply returns 5), and *out is the empty snapshot (handled 1, commit ""). Settings, ASCII and full-width state,
//   the Double Pinyin scheme, models, packs, what was learned and the words of the user stay: nothing has to be sent again except the left context.
//   Double Pinyin and Hanyu Pinyin need a table that is not kept for other layouts: the call starts a thread that builds it and returns at once, and
//   a key that comes before the table is ready waits for it. The old layout's table is freed. The thread uses nothing of the engine: the engine
//   may be used, switched again or freed meanwhile. It does hold the lexicon: with lexicon-core.sjlx in use, that file stays open until the
//   build ends, which can be after shanjie_engine_free has returned.
//   1 engine or out NULL (*out set to NULL first whenever out != NULL); 2 layout > 3 (state unchanged, *out NULL); 4 internal error (engine reset
//   in discard mode, *out NULL, the layout unspecified: build another engine).
int32_t shanjie_engine_set_layout(ShanjieEngine *engine, uint32_t layout, ShanjieOutput **out);

// engine_trim_memory (docs/spec/c-abi.md §4.3, §5.4): releases cached working memory and rebuildable caches under memory pressure
//   or idle timeout (drops TinyLM's reusable Scratch, pred_scratch, and WeightScratchSlot buffers, drops the other rebuildable lazy
//   caches, and, when no composition is open, purges the process-wide 4 KiB BlockCache, drops the decode caches and shrinks the idle
//   composition buffers; with a composition open its decode caches stay until it ends, and the BlockCache until the first call after
//   that). The scores the rerank kept of a Zhuyin composition's stretches (docs/spec/semantic-rerank.md 6.3) go in every call, with a
//   composition open too: the next rerank works them out again. The tables of the digit row and the words of the English follower table
//   (when there is one) stay: rebuilding them walks the whole prediction index, which the next key would have to wait for. Memory pressure
//   and the idle timeout get the same.
//   Must be called on the engine's owning thread; safe while background rerank or prediction jobs are in flight (TinyLM scratch and
//   weight-scratch trimming uses non-blocking try_lock, while BlockCache shard purging may briefly wait on a shard mutex with all disk
//   I/O kept outside the lock). Never disturbs an active composition, left context, candidate window, prediction row or learner. Rerank and
//   prediction row jobs planned before the call still run and apply, with one difference: a row job for which the small
//   model still has words to begin on no longer runs it, so its row has the same items in the order they have without one
//   (docs/spec/prediction.md 3.3 step 8). One already past that applies in the order of the model; nothing of it is kept.
//   0 ok; 1 engine is NULL; 4 internal error (does NOT reset the engine).
int32_t shanjie_engine_trim_memory(ShanjieEngine *engine);

// Batch import of userwords.tsv rows (docs/spec/user-words.md, docs/spec/c-abi.md, docs/spec/privacy.md §6.2).
//   Settings manual single-word add routes through this same entry point (1-row TSV).
//   dry_run == 1 previews against in-memory UserWords with zero disk I/O; dry_run == 0 commits atomically via UserStore::change.
//   Privacy gate: returns SHANJIE_NO_CHANGE (5) on both dry_run == 1 and dry_run == 0 when
//   (!composition_empty() && (!learning || paused)) || !learning_read.
//   Errors are strictly numeric (line_no, reason_code), capped at 64 (R2: zero user text).
//   Code 4 (internal error) does NOT reset the engine.
#define SHANJIE_IMPORT_FORMAT_AUTO 0u
#define SHANJIE_IMPORT_FORMAT_TSV  1u
#define SHANJIE_IMPORT_FORMAT_CSV  2u

#define SHANJIE_IMPORT_COLS_AUTO         0u
#define SHANJIE_IMPORT_COLS_READING_WORD 1u
#define SHANJIE_IMPORT_COLS_WORD_READING 2u

#define SHANJIE_IMPORT_MAX_ERRORS 64u

// Numeric-only row rejection reason codes (R2: zero user text).
#define SHANJIE_IMPORT_ERR_RECORD_TOO_LONG 1u // raw record > 512 B or raw field > 256 B
#define SHANJIE_IMPORT_ERR_MALFORMED_QUOTE 2u // unclosed quote, stray quote, or CR/LF inside quote
#define SHANJIE_IMPORT_ERR_COLUMN_COUNT    3u // != 2 columns
#define SHANJIE_IMPORT_ERR_INVALID_WORD    4u // not 2..=8 Han chars or forbidden control/BiDi/symbol
#define SHANJIE_IMPORT_ERR_INVALID_READING 5u // syllable count != word len or unknown lexicon syllable

typedef struct ShanjieUserWordsImportError {
  uint32_t line_no;     // 1-based source line number
  uint32_t reason_code; // SHANJIE_IMPORT_ERR_*
} ShanjieUserWordsImportError;

typedef struct ShanjieUserWordsImportResult {
  uint32_t valid_new;   // unique valid rows not active in UserWords (includes re-activated suspended rows)
  uint32_t duplicate;   // valid rows already active in UserWords or duplicated earlier in the same batch
  uint32_t invalid;     // total rejected rows (may exceed error_count when > 64)
  uint32_t over_cap;    // count of valid_new rows exceeding MAX_WORDS (5,000) capacity
  uint32_t applied;     // 1 if dry_run == 0 wrote userwords.tsv; 0 on dry_run == 1 or no-op (valid_new == 0)
  uint32_t error_count; // <= SHANJIE_IMPORT_MAX_ERRORS (64)
  const ShanjieUserWordsImportError *errors; // NULL when error_count == 0
} ShanjieUserWordsImportResult;

int32_t shanjie_engine_user_words_import(
  ShanjieEngine *engine,
  const uint8_t *data,
  size_t len,
  uint32_t format,
  uint32_t col_order,
  uint32_t dry_run,
  ShanjieUserWordsImportResult **out
);
void shanjie_user_words_import_free(ShanjieUserWordsImportResult *res);

// Read-only homophone rank / score / rule / learning inspector (docs/spec/c-abi.md, docs/spec/privacy.md §6.2).
//   Accepts bounded UTF-8 query (<= 128 B, Zhuyin reading or Han word) and optional left_ctx (<= 64 B, <= 2 Han chars).
//   Han-word resolution uses O(1) Lexicon::by_word primary winner plus UserWords/Learner readings when learning_read == true.
//   Secondary lexicon readings of polyphones are queried directly by Zhuyin.
//   When learning_read == false, ALL Learner and UserWords lookups are short-circuited.
//   Reports matched learning tier strictly as SHANJIE_CTX_* enum (0..=4), NEVER raw Record::context.
//   Excludes EN_PREFIX, UserWords::suspended, and records below PRUNE_FLOOR.
//   Strings live in one flat buffer wiped on shanjie_inspect_free; NULL is a no-op.
//   Code 4 (internal error) does NOT reset the engine.
#define SHANJIE_INSPECT_MAX_QUERY_BYTES 128u
#define SHANJIE_INSPECT_MAX_LEFT_BYTES  64u
#define SHANJIE_INSPECT_MAX_GROUPS      16u
#define SHANJIE_INSPECT_MAX_CANDIDATES  512u

// Candidate primary source layer.
// Note: names-add.tsv / sandhi-add.tsv / colloquial lexicon rows map to OVERLAY (merged lexicon layer);
// base lexicon rows map to BASE; enabled domain pack rows map to PACK.
#define SHANJIE_SRC_BASE      0u
#define SHANJIE_SRC_OVERLAY   1u
#define SHANJIE_SRC_PACK      2u
#define SHANJIE_SRC_USER_WORD 3u
#define SHANJIE_SRC_NEW_WORD  4u

// Matched learning context tier (R2: enum only, NEVER raw Record::context).
#define SHANJIE_CTX_NONE      0u
#define SHANJIE_CTX_EXACT     1u
#define SHANJIE_CTX_LAST_CHAR 2u
#define SHANJIE_CTX_GLOBAL    3u
#define SHANJIE_CTX_NEW_WORD  4u

// Active scoring / ranking rule bitflags.
#define SHANJIE_RULE_BOOST         (1u << 0) // word-boost / pack-boost applied
#define SHANJIE_RULE_DEMOTE        (1u << 1) // sensitive-word demote applied
#define SHANJIE_RULE_VARIANT_ORDER (1u << 2) // variant-order adjustment applied
#define SHANJIE_RULE_USER_WORD     (1u << 3) // entry is in userwords.tsv
#define SHANJIE_RULE_CONTEXT_LEARN (1u << 4) // Exact or LastChar context learning applied
#define SHANJIE_RULE_GLOBAL_LEARN  (1u << 5) // Global learning weight applied
#define SHANJIE_RULE_DECAYED       (1u << 6) // stored Record weight > decayed weight at today (age > 0 days)

typedef struct ShanjieInspectCandidate {
  const char *word;        // NUL-terminated UTF-8 inside flat wiped buffer
  uint32_t rank;           // 1-based rank within this reading group
  uint32_t source;         // SHANJIE_SRC_*
  uint32_t rule_flags;     // bitmask of SHANJIE_RULE_*
  uint32_t context_match;  // SHANJIE_CTX_*
  double base_score;       // lexicon / initial score before boost/demote/learning/user override
  double effective_score;  // final ranking score matching lm.rs order
  double learned_weight;   // decayed learning weight at today (0.0 when unlearned / user_word-only)
  int64_t last_used_day;   // learning.tsv day number (0 when unlearned / user_word-only)
} ShanjieInspectCandidate;

typedef struct ShanjieInspectGroup {
  const char *reading;     // NUL-terminated Zhuyin reading separated by single spaces
  uint32_t candidate_count;
  const ShanjieInspectCandidate *candidates; // NULL when candidate_count == 0
} ShanjieInspectGroup;

typedef struct ShanjieInspectResult {
  uint32_t group_count;
  const ShanjieInspectGroup *groups; // NULL when group_count == 0
} ShanjieInspectResult;

int32_t shanjie_engine_inspect_reading(
  const ShanjieEngine *engine,
  const uint8_t *query,
  size_t query_len,
  const uint8_t *left_ctx,
  size_t left_len,
  ShanjieInspectResult **out
);
void shanjie_inspect_free(ShanjieInspectResult *res);

#ifdef __cplusplus
}
#endif

#endif /* SHANJIE_H */
