/* docs/spec/c-abi.md §9: compile and link shanjie.h against libcore.a. Usage: abi_smoke <data_dir> <lm_path> [learning_dir].
 * On failure prints only the check number (never string contents) and exits 1. */
#include "shanjie.h"

/* docs/spec/c-abi.md §9 allows no other include; this is the standard prototype. */
int printf(const char *, ...);

/* On failure the process exits right away, so early returns leak nothing that matters. */
#define CHECK(n, cond) do { if (!(cond)) return (n); } while (0)

static int str_eq(const char *a, const char *b) {
  if (a == 0 || b == 0) return 0;
  while (*a && *a == *b) { a++; b++; }
  return *a == *b;
}

static int has_cand(const ShanjieOutput *o, const char *w) {
  for (uint32_t i = 0; o && i < o->candidate_count; i++) {
    if (str_eq(o->candidates[i], w)) return 1;
  }
  return 0;
}

static ShanjieKey ch_key(char c) { ShanjieKey k = {1u, (uint32_t)(unsigned char)c, 0u}; return k; }
static ShanjieKey kp_key(char c) { ShanjieKey k = {16u, (uint32_t)(unsigned char)c, 0u}; return k; }
static ShanjieKey kind_key(uint32_t kind) { ShanjieKey k = {kind, 0u, 0u}; return k; }

/* ' ' in a key string is the space bar (tone 1); everything else is a CHAR key. */
static ShanjieKey key_of(char c) { return c == ' ' ? kind_key(2u) : ch_key(c); }

/* Send keys, freeing every output. */
static int type(ShanjieEngine *e, const char *keys) {
  for (; *keys; keys++) {
    ShanjieOutput *o = 0;
    if (shanjie_engine_key(e, key_of(*keys), &o) != 0 || o == 0) return 0;
    shanjie_output_free(o);
  }
  return 1;
}

/* Send keys; returns the output of the last key (caller frees), or NULL on any failure. */
static ShanjieOutput *type_last(ShanjieEngine *e, const char *keys) {
  ShanjieOutput *o = 0;
  for (; *keys; keys++) {
    if (o) shanjie_output_free(o);
    o = 0;
    if (shanjie_engine_key(e, key_of(*keys), &o) != 0 || o == 0) return 0;
  }
  return o;
}

/* Returns 0 on success, otherwise a check number (base + n). */
static int run(const char *dir, uint32_t layout, const char *nihao, const char *ni, int base) {
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  CHECK(base + 1, shanjie_engine_new(dir, layout, &e) == 0 && e != 0);
  CHECK(base + 2, type(e, nihao));
  CHECK(base + 3, shanjie_engine_key(e, kind_key(3), &o) == 0 && o != 0); /* ENTER */
  CHECK(base + 4, o->handled == 1);
  CHECK(base + 5, str_eq(o->commit, "\xe4\xbd\xa0\xe5\xa5\xbd")); /* 你好 */
  CHECK(base + 6, str_eq(o->preedit, ""));
  CHECK(base + 7, o->cursor_utf16 == 0);
  CHECK(base + 8, o->candidate_count == 0);
  CHECK(base + 9, o->candidates == 0);
  CHECK(base + 10, o->candidate_selected == -1);
  shanjie_output_free(o);
  o = 0;
  CHECK(base + 11, type(e, ni));
  CHECK(base + 12, shanjie_engine_key(e, kind_key(2), &o) == 0 && o != 0); /* SPACE */
  CHECK(base + 13, o->candidate_count >= 1 && o->candidate_count <= 9);
  CHECK(base + 14, o->candidates != 0 && o->candidates[0] != 0);
  CHECK(base + 15, o->candidate_selected == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(base + 16, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  CHECK(base + 17, str_eq(o->commit, ""));
  CHECK(base + 18, str_eq(o->preedit, ""));
  shanjie_output_free(o);
  shanjie_engine_free(e);
  return 0;
}

/* S2c (docs/spec/c-abi.md), on dev302 row 287, reading
 *   ㄎㄜˇ ㄧˇ ㄉㄧㄢˋ ㄧ ㄍㄜ˙ ㄙㄢˋ ㄖㄜˋ ㄉㄧㄢˋ
 * standard keys `dk3u32u04u_ek7n04bk42u04` (_ = space bar). Expected top-1 on v1.4.0 (SJ-LM-8-18M + unified trigram.sjt3):
 *   no LM (unigram)  可以店一個散熱店
 *   chat / formal    可以墊一個散熱墊 (both profiles share λ=0.75, β=1.0, and unified data/lm/trigram.sjt3) */
#define ROW287 "dk3u32u04u ek7n04bk42u04"
#define UNIGRAM "\xe5\x8f\xaf\xe4\xbb\xa5\xe5\xba\x97\xe4\xb8\x80\xe5\x80\x8b\xe6\x95\xa3\xe7\x86\xb1\xe5\xba\x97"
#define CHAT "\xe5\x8f\xaf\xe4\xbb\xa5\xe5\xa2\x8a\xe4\xb8\x80\xe5\x80\x8b\xe6\x95\xa3\xe7\x86\xb1\xe5\xa2\x8a"
#define FORMAL "\xe5\x8f\xaf\xe4\xbb\xa5\xe5\xa2\x8a\xe4\xb8\x80\xe5\x80\x8b\xe6\x95\xa3\xe7\x86\xb1\xe5\xa2\x8a"

/* Press Enter; 1 when it is handled and commits `want` with an empty preedit. */
static int enter_commits(ShanjieEngine *e, const char *want) {
  ShanjieOutput *o = 0;
  int ok;
  if (shanjie_engine_key(e, kind_key(3u), &o) != 0 || o == 0) return 0;
  ok = o->handled == 1 && str_eq(o->commit, want) && str_eq(o->preedit, "");
  shanjie_output_free(o);
  return ok;
}

/* Type the row; 1 when the preedit after the last key is `want`. */
static int row_shows(ShanjieEngine *e, const char *want) {
  ShanjieOutput *o = type_last(e, ROW287);
  int ok = o != 0 && str_eq(o->preedit, want);
  shanjie_output_free(o);
  return ok;
}

/* ㄍㄠˇ ㄨㄢˊ ㄌㄜ˙ (a reading the sensitive-word table changes on the 通語 SJ-LM-7-9.7M files, as the report ㄍㄠˇ ㄨㄢˊ ㄓㄜˋ ㄅㄛ did before them), standard keys; its two possible top-1 strings. */
#define REPORT_KEYS "el3j06xk7"
#define REPORT_ON "\xe6\x90\x9e\xe5\xae\x8c\xe4\xba\x86"  /* 搞完了 */
#define REPORT_OFF "\xe7\x9d\xaa\xe4\xb8\xb8\xe4\xba\x86" /* 睪丸了 */

/* Type the report and leave it composing; 1 when the preedit after the last key is `want`. */
static int report_shows(ShanjieEngine *e, const char *want) {
  ShanjieOutput *o = type_last(e, REPORT_KEYS);
  int ok = o != 0 && str_eq(o->preedit, want);
  shanjie_output_free(o);
  return ok;
}

static int run_lm(const char *dir, const char *lm, const char *missing) {
  static ShanjieOutput dummy; /* non-NULL sentinel: proves *out is overwritten */
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  uint32_t mode;
  CHECK(301, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(302, row_shows(e, UNIGRAM) && enter_commits(e, UNIGRAM));
  CHECK(303, shanjie_engine_load_lm(e, lm) == 0);
  CHECK(304, row_shows(e, CHAT));
  CHECK(305, shanjie_engine_set_profile(e, 1, &o) == 0 && o != 0);
  CHECK(306, o->handled == 1 && str_eq(o->commit, ""));
  CHECK(307, str_eq(o->preedit, FORMAL));
  shanjie_output_free(o);
  o = 0;
  CHECK(308, enter_commits(e, FORMAL));
  /* A failed load keeps the previous LM. */
  CHECK(309, shanjie_engine_load_lm(e, missing) == 3);
  CHECK(310, row_shows(e, FORMAL) && enter_commits(e, FORMAL));
  /* Out-of-range profile: code 2, *out NULL, nothing changes. */
  o = &dummy;
  CHECK(311, shanjie_engine_set_profile(e, 7, &o) == 2 && o == 0);
  /* set_demote (docs/spec/decoder.md §2.4): 0 or 1, else 2; NULL engine or out 1; recomputes
   * like set_profile. REPORT is ㄍㄠˇ ㄨㄢˊ ㄌㄜ˙ (standard keys): 搞完了 with the
   * table on (the default), 睪丸了 with it off, so a set_demote that does nothing fails here. */
  CHECK(701, shanjie_engine_set_demote(0, 1, &o) == 1 && o == 0);
  CHECK(702, shanjie_engine_set_demote(e, 1, 0) == 1);
  o = &dummy;
  CHECK(703, shanjie_engine_set_demote(e, 2, &o) == 2 && o == 0);
  CHECK(704, report_shows(e, REPORT_ON));
  CHECK(705, shanjie_engine_set_demote(e, 0, &o) == 0 && o != 0 && str_eq(o->preedit, REPORT_OFF)); /* mid-composition */
  shanjie_output_free(o);
  o = 0;
  CHECK(706, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(707, report_shows(e, REPORT_OFF));
  CHECK(708, shanjie_engine_set_demote(e, 1, &o) == 0 && o != 0 && str_eq(o->preedit, REPORT_ON));
  shanjie_output_free(o);
  o = 0;
  CHECK(709, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  /* Reset (both modes) keeps the LM and the formal profile. */
  for (mode = 0; mode <= 1; mode++) {
    int b = 312 + (int)mode * 3;
    CHECK(b, type(e, "vu/4cl3"));
    CHECK(b + 1, shanjie_engine_reset(e, mode, &o) == 0 && o != 0);
    shanjie_output_free(o);
    o = 0;
    CHECK(b + 2, row_shows(e, FORMAL) && enter_commits(e, FORMAL));
  }
  /* V3 + PRED-CHAIN-2 (docs/spec/prediction.md §1.1, §3.6): the first key shows the prediction row in the
   * candidate fields, not entered (selected -1, one row); pick selects from it and opens the continuous
   * next-word prediction row (still passive, selected -1); after reset (no row) pick is 2 with *out NULL. */
  o = type_last(e, "s"); /* ㄋ */
  CHECK(801, o != 0 && o->candidate_count >= 1 && o->candidate_count <= 9 && o->candidates != 0);
  CHECK(802, o->candidate_selected == -1 && o->candidate_columns == 0 && o->candidate_first == 0);
  CHECK(803, o->candidate_total == o->candidate_count);
  shanjie_output_free(o);
  o = 0;
  CHECK(804, shanjie_engine_pick(e, 0u, &o) == 0 && o != 0 && o->handled == 1);
  CHECK(805, o->candidate_count >= 1 && o->candidate_count <= 9 && o->candidates != 0
             && o->candidate_selected == -1 && o->candidate_columns == 0 && o->candidate_first == 0
             && o->candidate_total == o->candidate_count
             && str_eq(o->commit, "") && !str_eq(o->preedit, ""));
  shanjie_output_free(o);
  o = 0;
  CHECK(806, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = &dummy;
  CHECK(807, shanjie_engine_pick(e, 0u, &o) == 2 && o == 0);
  o = 0;
  /* set_prediction (docs/spec/prediction.md §7): NULL -> 1, other values -> 2 with *out NULL, 0 clears the row in the
   * snapshot, 1 brings it back for the same composition. */
  CHECK(810, shanjie_engine_set_prediction(0, 1, &o) == 1 && o == 0);
  CHECK(811, shanjie_engine_set_prediction(e, 1, 0) == 1);
  o = &dummy;
  CHECK(812, shanjie_engine_set_prediction(e, 2, &o) == 2 && o == 0);
  o = type_last(e, "s");
  CHECK(813, o != 0 && o->candidate_count >= 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(814, shanjie_engine_set_prediction(e, 0, &o) == 0 && o != 0 && o->handled == 1 && o->candidate_count == 0 && o->candidate_selected == -1);
  shanjie_output_free(o);
  o = 0;
  CHECK(815, shanjie_engine_set_prediction(e, 1, &o) == 0 && o != 0 && o->candidate_count >= 1 && o->candidate_selected == -1);
  shanjie_output_free(o);
  o = 0;
  CHECK(816, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  /* set_candidate_vertical (docs/spec/macos-shell.md §8.6.2): codes like set_prediction; candidate_vertical is the
   * struct's last field (read through the header, so the C layout is checked): 0 horizontal, 2 the vertical prediction row,
   * 1 the vertical candidate window. The window keeps its orientation when the setting changes. */
  o = 0;
  CHECK(830, shanjie_engine_set_candidate_vertical(0, 1, &o) == 1 && o == 0);
  CHECK(831, shanjie_engine_set_candidate_vertical(e, 1, 0) == 1);
  o = &dummy;
  CHECK(832, shanjie_engine_set_candidate_vertical(e, 2, &o) == 2 && o == 0);
  o = type_last(e, "s");
  CHECK(833, o != 0 && o->candidate_count >= 1 && o->candidate_selected == -1 && o->candidate_vertical == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(834, shanjie_engine_set_candidate_vertical(e, 1, &o) == 0 && o != 0 && o->candidate_count >= 1);
  CHECK(835, o->candidate_selected == -1 && o->candidate_columns == 0 && o->candidate_first == 0 && o->candidate_vertical == 2);
  shanjie_output_free(o);
  o = type_last(e, "u3 "); /* ㄋㄧˇ, then space opens the window */
  CHECK(836, o != 0 && o->candidate_selected == 0 && o->candidate_columns == 0 && o->candidate_vertical == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(837, shanjie_engine_set_candidate_vertical(e, 0, &o) == 0 && o != 0 && o->candidate_vertical == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(838, shanjie_engine_reset(e, 1, &o) == 0 && o != 0 && o->candidate_vertical == 0);
  shanjie_output_free(o);
  o = type_last(e, "s");
  CHECK(839, o != 0 && o->candidate_count >= 1 && o->candidate_vertical == 0);
  /* The two appended fields (docs/spec/english-mixed.md §4.6) are 0 without an English run; their non-zero values are the Rust FFI test's. */
  CHECK(841, o->english_run_utf16_start == 0 && o->english_run_utf16_len == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(840, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  /* set_candidate_forward (docs/spec/keys-and-composition.md §6.1): codes like set_candidate_vertical; the snapshot is handled 1 with an empty commit. */
  o = 0;
  CHECK(845, shanjie_engine_set_candidate_forward(0, 1, &o) == 1 && o == 0);
  CHECK(846, shanjie_engine_set_candidate_forward(e, 1, 0) == 1);
  o = &dummy;
  CHECK(847, shanjie_engine_set_candidate_forward(e, 2, &o) == 2 && o == 0);
  CHECK(848, shanjie_engine_set_candidate_forward(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->commit[0] == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(849, shanjie_engine_set_candidate_forward(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* set_key_scheme (docs/spec/keys-and-composition.md §4.1): codes like set_candidate_vertical; 0 is the default and a snapshot with nothing shown. */
  o = 0;
  CHECK(850, shanjie_engine_set_key_scheme(0, 1, &o) == 1 && o == 0);
  CHECK(851, shanjie_engine_set_key_scheme(e, 1, 0) == 1);
  o = &dummy;
  CHECK(852, shanjie_engine_set_key_scheme(e, 3, &o) == 2 && o == 0);
  CHECK(853, shanjie_engine_set_key_scheme(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->candidate_count == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(854, shanjie_engine_set_key_scheme(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* set_full_width and full_width (docs/spec/keys-and-composition.md §4.1.2): codes like set_candidate_vertical; the state reads back; the shell's value survives. */
  {
    uint32_t fw = 7;
    o = 0;
    CHECK(855, shanjie_engine_set_full_width(0, 1, &o) == 1 && o == 0);
    CHECK(856, shanjie_engine_set_full_width(e, 1, 0) == 1);
    o = &dummy;
    CHECK(857, shanjie_engine_set_full_width(e, 2, &o) == 2 && o == 0);
    CHECK(858, shanjie_engine_full_width(0, &fw) == 1 && shanjie_engine_full_width(e, 0) == 1 && fw == 7);
    CHECK(859, shanjie_engine_full_width(e, &fw) == 0 && fw == 0);
    CHECK(868, shanjie_engine_set_full_width(e, 1, &o) == 0 && o != 0 && o->handled == 1);
    shanjie_output_free(o);
    CHECK(869, shanjie_engine_full_width(e, &fw) == 0 && fw == 1);
    o = 0;
    CHECK(878, shanjie_engine_set_full_width(e, 0, &o) == 0 && o != 0);
    shanjie_output_free(o);
  }
  /* set_ctrl_punct (docs/spec/keys-and-composition.md §4.1.1): codes like set_candidate_forward; what the keys do is core/tests/engine_ctrl_punct.rs's. */
  o = 0;
  CHECK(880, shanjie_engine_set_ctrl_punct(0, 1, &o) == 1 && o == 0);
  CHECK(881, shanjie_engine_set_ctrl_punct(e, 1, 0) == 1);
  o = &dummy;
  CHECK(882, shanjie_engine_set_ctrl_punct(e, 3, &o) == 2 && o == 0);
  CHECK(883, shanjie_engine_set_ctrl_punct(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->commit[0] == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(884, shanjie_engine_set_ctrl_punct(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1050, shanjie_engine_set_ctrl_punct(e, 2, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1051, shanjie_engine_set_ctrl_punct(e, 0, &o) == 0 && o != 0);
  shanjie_output_free(o);
  /* The key-habit details (docs/spec/keys-and-composition.md §4.1.5): the same codes; what the keys do is core/tests/engine_key_habit.rs's. */
  o = 0;
  CHECK(1052, shanjie_engine_set_shift_punct(0, 1, &o) == 1 && o == 0);
  CHECK(1053, shanjie_engine_set_shift_punct(e, 2, &o) == 2 && o == 0);
  CHECK(1054, shanjie_engine_set_shift_punct(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1055, shanjie_engine_set_backtick_key(0, 1, &o) == 1 && o == 0);
  CHECK(1056, shanjie_engine_set_backtick_key(e, 3, &o) == 2 && o == 0);
  CHECK(1057, shanjie_engine_set_backtick_key(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1058, shanjie_engine_set_shift_letter(0, 1, &o) == 1 && o == 0);
  CHECK(1059, shanjie_engine_set_shift_letter(e, 3, &o) == 2 && o == 0);
  CHECK(1064, shanjie_engine_set_shift_letter(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* set_selection_keys (docs/spec/keys-and-composition.md §4.1.6): codes like set_ctrl_punct; what the keys do is core/tests/engine_selection_keys.rs's. */
  o = 0;
  CHECK(895, shanjie_engine_set_selection_keys(0, 1, &o) == 1 && o == 0);
  CHECK(896, shanjie_engine_set_selection_keys(e, 1, 0) == 1);
  o = &dummy;
  CHECK(897, shanjie_engine_set_selection_keys(e, 2, &o) == 2 && o == 0);
  CHECK(898, shanjie_engine_set_selection_keys(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->commit[0] == 0 && o->candidate_keys == 0u);
  shanjie_output_free(o);
  o = 0;
  CHECK(899, shanjie_engine_set_selection_keys(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* set_symbol_menu (docs/spec/keys-and-composition.md §4.1.2): 0 or 1; returns snapshot. */
  o = 0;
  CHECK(890, shanjie_engine_set_symbol_menu(0, 1, &o) == 1 && o == 0);
  CHECK(891, shanjie_engine_set_symbol_menu(e, 1, 0) == 1);
  o = &dummy;
  CHECK(892, shanjie_engine_set_symbol_menu(e, 2, &o) == 2 && o == 0);
  CHECK(893, shanjie_engine_set_symbol_menu(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->commit[0] == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(894, shanjie_engine_set_symbol_menu(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* set_space_behavior (docs/spec/keys-and-composition.md §4.1.4): 0, 1 or 2; what Space does is core/tests/engine_space_behavior.rs's. */
  o = 0;
  CHECK(885, shanjie_engine_set_space_behavior(0, 1, &o) == 1 && o == 0);
  CHECK(886, shanjie_engine_set_space_behavior(e, 1, 0) == 1);
  o = &dummy;
  CHECK(887, shanjie_engine_set_space_behavior(e, 3, &o) == 2 && o == 0);
  CHECK(888, shanjie_engine_set_space_behavior(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->commit[0] == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(889, shanjie_engine_set_space_behavior(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* set_punct_layout (docs/spec/keys-and-composition.md §8.1): codes like set_key_scheme; with 1 the ' key is U+3001. */
  o = 0;
  CHECK(860, shanjie_engine_set_punct_layout(0, 1, &o) == 1 && o == 0);
  CHECK(861, shanjie_engine_set_punct_layout(e, 1, 0) == 1);
  o = &dummy;
  CHECK(862, shanjie_engine_set_punct_layout(e, 4, &o) == 2 && o == 0);
  CHECK(863, shanjie_engine_set_punct_layout(e, 1, &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, ""));
  shanjie_output_free(o);
  o = type_last(e, "'s"); /* the mark, then an unfinished syllable */
  CHECK(864, o != 0 && str_eq(o->preedit, "\xe3\x80\x81\xe3\x84\x8b"));
  shanjie_output_free(o);
  /* reset mode 2 (docs/spec/keys-and-composition.md §7.2): the unfinished syllable goes and the rest is sent; mode 3 is refused. */
  o = 0;
  CHECK(865, shanjie_engine_reset(e, 2, &o) == 0 && o != 0 && str_eq(o->commit, "\xe3\x80\x81") && str_eq(o->preedit, ""));
  shanjie_output_free(o);
  o = &dummy;
  CHECK(866, shanjie_engine_reset(e, 3, &o) == 2 && o == 0);
  CHECK(890, shanjie_engine_set_punct_layout(e, 3, &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, ""));
  shanjie_output_free(o);
  o = 0;
  CHECK(867, shanjie_engine_set_punct_layout(e, 0, &o) == 0 && o != 0);
  shanjie_output_free(o);
  /* set_abbreviation / set_candidate_length_cap (docs/spec/prediction.md §3.3, §6, §7): codes like set_prediction; with abbreviation on, s then t are two units (preedit ㄋㄔ) and turning it off drops them; toggling candidate_length_cap recomputes the row. */
  o = 0;
  CHECK(820, shanjie_engine_set_abbreviation(0, 1, &o) == 1 && o == 0);
  CHECK(821, shanjie_engine_set_abbreviation(e, 1, 0) == 1);
  o = &dummy;
  CHECK(822, shanjie_engine_set_abbreviation(e, 2, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(870, shanjie_engine_set_candidate_length_cap(0, 1, &o) == 1 && o == 0);
  CHECK(871, shanjie_engine_set_candidate_length_cap(e, 1, 0) == 1);
  o = &dummy;
  CHECK(872, shanjie_engine_set_candidate_length_cap(e, 2, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(873, shanjie_engine_set_candidate_length_cap(e, 0xffffffffu, &o) == 2 && o == 0);
  o = type_last(e, "vu0"); /* ㄒㄧㄢ: cap 0 holds 現在 (\xe7\x8f\xbe\xe5\x9c\xa8), cap 1 keeps only 1-char words */
  CHECK(874, o != 0 && has_cand(o, "\xe7\x8f\xbe\xe5\x9c\xa8"));
  shanjie_output_free(o);
  o = 0;
  CHECK(875, shanjie_engine_set_candidate_length_cap(e, 1, &o) == 0 && o != 0 && o->candidate_count >= 1 && !has_cand(o, "\xe7\x8f\xbe\xe5\x9c\xa8"));
  shanjie_output_free(o);
  o = 0;
  CHECK(876, shanjie_engine_set_candidate_length_cap(e, 0, &o) == 0 && o != 0 && has_cand(o, "\xe7\x8f\xbe\xe5\x9c\xa8"));
  shanjie_output_free(o);
  o = 0;
  CHECK(877, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(823, shanjie_engine_set_abbreviation(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = type_last(e, "st");
  CHECK(824, o != 0 && str_eq(o->preedit, "\xe3\x84\x8b\xe3\x84\x94"));
  shanjie_output_free(o);
  o = 0;
  CHECK(825, shanjie_engine_set_abbreviation(e, 0, &o) == 0 && o != 0 && str_eq(o->preedit, ""));
  shanjie_output_free(o);
  o = 0;
  CHECK(826, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  shanjie_engine_free(e);
  return 0;
}

/* s3e: set_punctuation return codes; behaviour is covered by the Rust tests. */
static int run_punct(const char *dir) {
  ShanjieEngine *e = 0;
  CHECK(401, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(402, shanjie_engine_set_punctuation(0, "\xef\xbc\x8c\t\xe3\x80\x81\n") == 1);
  CHECK(403, shanjie_engine_set_punctuation(e, 0) == 1);
  CHECK(404, shanjie_engine_set_punctuation(e, "\xef\xbc\x8c\t\xe3\x80\x81\n") == 0); /* ，\t、 */
  CHECK(405, shanjie_engine_set_punctuation(e, "\xef\xbc\x8c\n") == 2);                  /* no alternative */
  CHECK(406, shanjie_engine_set_punctuation(e, "\xff\t\xe3\x80\x81") == 2);             /* not UTF-8 */
  shanjie_engine_free(e);
  return 0;
}

/* docs/spec/macos-shell.md §8.1: expand with DOWN, then mouse pick. Fields are read through the header's struct, so
 * a reordered Rust struct fails here. */
static int run_grid(const char *dir) {
  static ShanjieOutput dummy;
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  uint32_t total;
  CHECK(601, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(602, type(e, "su3"));
  CHECK(603, shanjie_engine_key(e, kind_key(2u), &o) == 0 && o != 0); /* SPACE opens, collapsed */
  CHECK(604, o->candidate_columns == 0 && o->candidate_first == 0 && o->candidate_count == 9);
  total = o->candidate_total;
  CHECK(605, total > 9);
  shanjie_output_free(o);
  CHECK(606, shanjie_engine_key(e, kind_key(10u), &o) == 0 && o != 0); /* DOWN expands */
  CHECK(607, o->candidate_columns == 9 && o->candidate_first == 0 && o->candidate_total == total);
  CHECK(608, o->candidate_selected == 0 && o->candidate_count == (total < 9u * 5u ? total : 9u * 5u));
  shanjie_output_free(o);
  o = &dummy;
  CHECK(609, shanjie_engine_pick(e, 1000u, &o) == 2 && o == 0);
  CHECK(610, shanjie_engine_pick(0, 0u, &o) == 1 && o == 0);
  CHECK(611, shanjie_engine_pick(e, 0u, 0) == 1);
  CHECK(612, shanjie_engine_pick(e, 1u, &o) == 0 && o != 0);
  CHECK(613, o->handled == 1 && o->candidate_count == 0 && o->candidate_columns == 0 && o->candidate_total == 0);
  CHECK(614, str_eq(o->commit, "") && !str_eq(o->preedit, ""));
  shanjie_output_free(o);
  o = &dummy;
  CHECK(615, shanjie_engine_pick(e, 0u, &o) == 2 && o == 0); /* closed */
  shanjie_engine_free(e);
  return 0;
}

/* S4: argument checks of the five learning functions. `learn_dir` (optional) is an empty, writable
 * directory for the calls that touch the learning file. */
static int run_learn(const char *dir, const char *learn_dir) {
  ShanjieEngine *e = 0;
  uint32_t flags = 7u;
  CHECK(501, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  /* NULL engine */
  CHECK(502, shanjie_engine_set_left_context(0, "") == 1);
  CHECK(503, shanjie_engine_set_learning(0, 1u) == 1);
  CHECK(504, shanjie_engine_learning_open(0, "x") == 1);
  CHECK(505, shanjie_engine_learning_clear(0) == 1);
  CHECK(506, shanjie_engine_learning_status(0, &flags) == 1 && flags == 7u);
  /* NULL argument */
  CHECK(507, shanjie_engine_learning_open(e, 0) == 1);
  CHECK(508, shanjie_engine_learning_status(e, 0) == 1);
  /* left context: NULL and "" mean none; anything not UTF-8 is 2 */
  CHECK(509, shanjie_engine_set_left_context(e, 0) == 0);
  CHECK(510, shanjie_engine_set_left_context(e, "") == 0);
  CHECK(511, shanjie_engine_set_left_context(e, "\xe5\xa5\xbd\xe4\xbb\x96") == 0);
  CHECK(512, shanjie_engine_set_left_context(e, "\xff\xfe") == 2);
  /* learning flag: 0 and 1 only; off by default */
  CHECK(513, shanjie_engine_set_learning(e, 2u) == 2);
  CHECK(514, shanjie_engine_set_learning(e, 1u) == 0);
  CHECK(515, shanjie_engine_set_learning(e, 0u) == 0);
  /* set_learning_read: NULL -> 1, >1 -> 2, 0/1 -> 0; on by default */
  CHECK(522, shanjie_engine_set_learning_read(0, 1u) == 1);
  CHECK(523, shanjie_engine_set_learning_read(e, 2u) == 2);
  CHECK(524, shanjie_engine_set_learning_read(e, 0xffffffffu) == 2);
  CHECK(525, shanjie_engine_set_learning_read(e, 0u) == 0);
  CHECK(526, shanjie_engine_set_learning_read(e, 1u) == 0);
  /* nothing written yet */
  CHECK(516, shanjie_engine_learning_status(e, &flags) == 0 && flags == 0u);
  /* no learning_open has succeeded: clear drops memory but returns 3, never a pretend success */
  CHECK(517, shanjie_engine_learning_clear(e) == 3);
  if (learn_dir) {
    CHECK(518, shanjie_engine_learning_open(e, learn_dir) == 0);
    CHECK(519, shanjie_engine_learning_status(e, &flags) == 0 && flags == 0u);
    CHECK(520, shanjie_engine_learning_clear(e) == 0);
    CHECK(521, shanjie_engine_learning_clear(e) == 0); /* a missing file is success */
  }
  shanjie_engine_free(e);
  return 0;
}

/* Type 你好, mark both characters with SHIFT+HOME and press ENTER; 1 when the mark is there, ENTER says `result` and leaves the composition alone, and
 * the ENTER after it commits (docs/spec/keys-and-composition.md §4.1.7). */
static int mark_says(ShanjieEngine *e, uint32_t result) {
  static const char nihao[] = "\xe4\xbd\xa0\xe5\xa5\xbd";
  ShanjieKey home = {11u, 0u, 1u};
  ShanjieOutput *o = 0;
  int ok;
  if (!type(e, "su3cl3") || shanjie_engine_key(e, home, &o) != 0 || o == 0) return 0;
  ok = o->user_word_marking == 1u && o->user_word_result == 0u && o->active_span_utf16_start == 0u && o->active_span_utf16_len == 2u && o->cursor_utf16 == 0u;
  shanjie_output_free(o);
  o = 0;
  if (!ok || shanjie_engine_key(e, kind_key(3u), &o) != 0 || o == 0) return 0;
  ok = o->user_word_marking == 0u && o->user_word_result == result && o->handled == 1 && str_eq(o->commit, "") && str_eq(o->preedit, nihao) && o->cursor_utf16 == 0u;
  shanjie_output_free(o);
  return ok && enter_commits(e, nihao);
}

/* docs/spec/user-words.md: the words of the user. `store` (optional) as `learn_dir` above; the learning file may be in it. */
static int run_user_words(const char *dir, const char *lm, const char *store) {
  static ShanjieUserWords dummy;
  static const char reading[] = "\xe3\x84\xa9\xe3\x84\x9d\xcb\x8b \xe3\x84\x92\xe3\x84\xa7\xe3\x84\xa3";
  static const char word[] = "\xe9\x96\xb1\xe5\xbf\x83";
  ShanjieEngine *e = 0;
  static ShanjieOutput no_out;
  ShanjieUserWords *w = &dummy;
  ShanjieOutput *o = 0;
  uint64_t version;
  CHECK(1901, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(1902, SHANJIE_FULL == 6 && SHANJIE_UNAVAILABLE == 7 && SHANJIE_STALE == 8);
  CHECK(1903, shanjie_engine_user_words_open(0, "x") == 1 && shanjie_engine_user_words_open(e, 0) == 1);
  CHECK(1904, shanjie_engine_user_words_open(e, "\xff") == 2);
  CHECK(1905, shanjie_engine_user_words_list(0, 0u, 1u, &w) == 1 && w == 0);
  CHECK(1906, shanjie_engine_user_words_list(e, 0u, 1u, 0) == 1);
  w = &dummy;
  CHECK(1907, shanjie_engine_user_words_list(e, 0u, 0u, &w) == 2 && w == 0);
  CHECK(1908, shanjie_engine_user_words_list(e, 0u, 257u, &w) == 2 && w == 0);
  CHECK(1909, shanjie_engine_user_word_add(0, reading, word) == 1 && shanjie_engine_user_word_add(e, 0, word) == 1);
  CHECK(1910, shanjie_engine_user_word_remove(0, reading, word) == 1 && shanjie_engine_user_word_remove(e, reading, 0) == 1);
  CHECK(1911, shanjie_engine_user_words_discard(0, 0u, 1u) == 1 && shanjie_engine_user_words_clear(0) == 1);
  /* not open: the list says so, and learning is off */
  CHECK(1912, shanjie_engine_user_words_list(e, 0u, 1u, &w) == 0 && w != 0);
  CHECK(1913, w->state == 0u && w->reason == 0u && w->version == 0u && w->total == 0u && w->count == 0u && w->items == 0);
  shanjie_user_words_free(w);
  shanjie_user_words_free(0);
  CHECK(1914, shanjie_engine_user_word_add(e, reading, word) == SHANJIE_NO_CHANGE);
  CHECK(1915, shanjie_engine_set_learning(e, 1u) == 0);
  CHECK(1916, shanjie_engine_user_word_add(e, reading, word) == SHANJIE_UNAVAILABLE);
  CHECK(1917, shanjie_engine_user_words_discard(e, 0u, 1u) == SHANJIE_UNAVAILABLE && shanjie_engine_user_words_clear(e) == SHANJIE_UNAVAILABLE);
  /* set_user_word_marking: codes like set_ctrl_punct; what the keys do is core/tests/engine_user_words_marking.rs's */
  CHECK(1940, shanjie_engine_set_user_word_marking(0, 1, &o) == 1 && o == 0);
  CHECK(1941, shanjie_engine_set_user_word_marking(e, 1, 0) == 1);
  o = &no_out;
  CHECK(1942, shanjie_engine_set_user_word_marking(e, 2, &o) == 2 && o == 0);
  CHECK(1943, shanjie_engine_set_user_word_marking(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->commit[0] == 0 && o->user_word_marking == 0u && o->user_word_result == 0u);
  shanjie_output_free(o);
  CHECK(1944, mark_says(e, SHANJIE_WORD_UNAVAILABLE));
  CHECK(1945, shanjie_engine_set_learning(e, 0u) == 0 && mark_says(e, SHANJIE_WORD_NOT_HERE) && shanjie_engine_set_learning(e, 1u) == 0);
  if (store != 0) {
    CHECK(1918, shanjie_engine_user_words_open(e, store) == 0);
    CHECK(1919, shanjie_engine_user_word_add(e, reading, word) == 0 && shanjie_engine_user_word_add(e, reading, word) == 0);
    CHECK(1920, shanjie_engine_user_word_add(e, reading, "x") == 2);
    w = 0;
    CHECK(1921, shanjie_engine_user_words_list(e, 0u, 256u, &w) == 0 && w != 0);
    CHECK(1922, w->state == 1u && w->total == 1u && w->count == 1u && w->unreadable == 0u && w->has_corrupt == 0u && w->version != 0u);
    CHECK(1923, str_eq(w->items[0].reading, reading) && str_eq(w->items[0].word, word) && w->items[0].flags == 0u);
    version = w->version;
    shanjie_user_words_free(w);
    CHECK(1924, shanjie_engine_user_words_discard(e, version, 0u) == 2 && shanjie_engine_user_words_discard(e, version, 4u) == 2);
    CHECK(1925, shanjie_engine_user_words_discard(e, version + 1u, 3u) == SHANJIE_STALE);
    CHECK(1926, shanjie_engine_user_words_discard(e, version, 3u) == 0);
    /* it is decoded, before the homophones of the lexicon */
    CHECK(1927, shanjie_engine_load_lm(e, lm) == 0 && type(e, "m,4vup "));
    CHECK(1928, enter_commits(e, word));
    CHECK(1929, shanjie_engine_user_word_remove(e, reading, word) == 0 && shanjie_engine_user_word_remove(e, reading, word) == 0);
    CHECK(1930, shanjie_engine_user_words_clear(e) == 0);
    CHECK(1946, mark_says(e, SHANJIE_WORD_ADDED) && mark_says(e, SHANJIE_WORD_ALREADY));
    CHECK(1947, shanjie_engine_user_words_clear(e) == 0);
  }
  shanjie_engine_free(e);
  return 0;
}

/* zhen-mixed (docs/spec/english-mixed.md §12): the codes of set_english, set_english_overwrite and set_english_key_order
 * through the header, and a revert through the C ABI (docs/spec/english-mixed.md §13.1). The behaviour itself is covered by
 * core/tests/engine_english.rs and the child-process test in ffi.rs. */
static int run_english(const char *dir) {
  static ShanjieOutput dummy;
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  CHECK(1001, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(1005, shanjie_engine_set_english(0, 1, &o) == 1 && o == 0);
  CHECK(1006, shanjie_engine_set_english(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1007, shanjie_engine_set_english(e, 2, &o) == 2 && o == 0);
  CHECK(1008, shanjie_engine_set_english(e, 1, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1009, shanjie_engine_set_english(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* zhen-revert: set_english_overwrite 0 and 1 give a snapshot (codes like set_english), 2 is 2, NULL engine or out is 1. */
  o = 0;
  CHECK(1010, shanjie_engine_set_english_overwrite(0, 1, &o) == 1 && o == 0);
  CHECK(1011, shanjie_engine_set_english_overwrite(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1012, shanjie_engine_set_english_overwrite(e, 2, &o) == 2 && o == 0);
  CHECK(1013, shanjie_engine_set_english_overwrite(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1014, shanjie_engine_set_english_overwrite(e, 1, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* zhen-keyorder: set_english_key_order has the codes of set_english_overwrite. */
  o = 0;
  CHECK(1015, shanjie_engine_set_english_key_order(0, 1, &o) == 1 && o == 0);
  CHECK(1016, shanjie_engine_set_english_key_order(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1017, shanjie_engine_set_english_key_order(e, 2, &o) == 2 && o == 0);
  CHECK(1018, shanjie_engine_set_english_key_order(e, 1, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1019, shanjie_engine_set_english_key_order(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1020, shanjie_engine_set_english_key_order(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  /* zhen-reapply: set_english_reversal_guard has the same codes. */
  o = 0;
  CHECK(1030, shanjie_engine_set_english_reversal_guard(0, 1, &o) == 1 && o == 0);
  CHECK(1031, shanjie_engine_set_english_reversal_guard(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1032, shanjie_engine_set_english_reversal_guard(e, 2, &o) == 2 && o == 0);
  CHECK(1033, shanjie_engine_set_english_reversal_guard(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1034, shanjie_engine_set_english_reversal_guard(e, 1, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* digit-reorder-349 (B1): set_digit_reorder_zhuyin_first (default 0) has the same codes. */
  o = 0;
  CHECK(10350, shanjie_engine_set_digit_reorder_zhuyin_first(0, 1, &o) == 1 && o == 0);
  CHECK(10351, shanjie_engine_set_digit_reorder_zhuyin_first(e, 1, 0) == 1);
  o = &dummy;
  CHECK(10352, shanjie_engine_set_digit_reorder_zhuyin_first(e, 2, &o) == 2 && o == 0);
  CHECK(10353, shanjie_engine_set_digit_reorder_zhuyin_first(e, 1, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(10354, shanjie_engine_set_digit_reorder_zhuyin_first(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* zhen-late-2: set_english_auto has the same codes. */
  o = 0;
  CHECK(1035, shanjie_engine_set_english_auto(0, 1, &o) == 1 && o == 0);
  CHECK(1036, shanjie_engine_set_english_auto(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1037, shanjie_engine_set_english_auto(e, 2, &o) == 2 && o == 0);
  CHECK(1038, shanjie_engine_set_english_auto(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1039, shanjie_engine_set_english_auto(e, 1, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1040, shanjie_engine_set_english_raw_preedit(0, 1, &o) == 1 && o == 0);
  CHECK(1041, shanjie_engine_set_english_raw_preedit(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1042, shanjie_engine_set_english_raw_preedit(e, 2, &o) == 2 && o == 0);
  CHECK(1043, shanjie_engine_set_english_raw_preedit(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1044, shanjie_engine_set_english_raw_preedit(e, 0, &o) == 0 && o != 0);
  shanjie_output_free(o);
  /* set_english_lower_first (docs/spec/english-mixed.md §4.8) has the codes of set_english_overwrite. */
  o = 0;
  CHECK(1045, shanjie_engine_set_english_lower_first(0, 1, &o) == 1 && o == 0);
  CHECK(1046, shanjie_engine_set_english_lower_first(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1047, shanjie_engine_set_english_lower_first(e, 2, &o) == 2 && o == 0);
  CHECK(1048, shanjie_engine_set_english_lower_first(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->commit[0] == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1049, shanjie_engine_set_english_lower_first(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  /* set_english_official_case and set_english_keep_lower (docs/spec/english-mixed.md §4.9): the codes, in the order they are checked. */
  {
    static uint8_t blank[16385];
    const uint8_t *words = (const uint8_t *)"macOS, git";
    const uint8_t *nowhere = (const uint8_t *)(uintptr_t)1;
    size_t i;
    for (i = 0; i < sizeof blank; i++) blank[i] = ' ';
    o = &dummy;
    CHECK(2700, shanjie_engine_set_english_official_case(0, 1, &o) == 1 && o == 0);
    CHECK(2701, shanjie_engine_set_english_official_case(e, 1, 0) == 1);
    o = &dummy;
    CHECK(2702, shanjie_engine_set_english_official_case(e, 2, &o) == 2 && o == 0);
    CHECK(2703, shanjie_engine_set_english_official_case(e, 0, &o) == 0 && o != 0 && o->handled == 1 && o->commit[0] == 0);
    shanjie_output_free(o);
    o = 0;
    CHECK(2704, shanjie_engine_set_english_official_case(e, 1, &o) == 0 && o != 0);
    shanjie_output_free(o);
    o = &dummy;
    CHECK(2705, shanjie_engine_set_english_keep_lower(0, words, 10, &o) == 1 && o == 0);
    CHECK(2706, shanjie_engine_set_english_keep_lower(e, words, 10, 0) == 1);
    o = &dummy;
    CHECK(2707, shanjie_engine_set_english_keep_lower(e, 0, 1, &o) == 1 && o == 0);
    o = &dummy;
    CHECK(2708, shanjie_engine_set_english_keep_lower(e, 0, (size_t)-1, &o) == 1 && o == 0);
    o = &dummy;
    CHECK(2709, shanjie_engine_set_english_keep_lower(e, blank, 16385, &o) == 2 && o == 0);
    o = &dummy;
    CHECK(2710, shanjie_engine_set_english_keep_lower(e, words, (size_t)-1, &o) == 2 && o == 0);
    o = &dummy;
    CHECK(2711, shanjie_engine_set_english_keep_lower(e, (const uint8_t *)"git # x", 7, &o) == 2 && o == 0);
    o = 0;
    CHECK(2712, shanjie_engine_set_english_keep_lower(e, blank, 16384, &o) == 0 && o != 0);
    shanjie_output_free(o);
    o = 0;
    CHECK(2713, shanjie_engine_set_english_keep_lower(e, 0, 0, &o) == 0 && o != 0);
    shanjie_output_free(o);
    o = 0;
    CHECK(2714, shanjie_engine_set_english_keep_lower(e, nowhere, 0, &o) == 0 && o != 0);
    shanjie_output_free(o);
    o = 0;
    CHECK(2715, shanjie_engine_set_english_keep_lower(e, words, 10, &o) == 0 && o != 0 && o->handled == 1 && o->commit[0] == 0);
    shanjie_output_free(o);
  }
  {
    uint32_t start = 42, len = 42;
    CHECK(1060, shanjie_engine_unfinished_span(e, &start, &len) == 0 && start == 0 && len == 0);
    CHECK(1061, shanjie_engine_unfinished_span(0, &start, &len) == 1 && start == 0 && len == 0);
    len = 42;
    CHECK(1062, shanjie_engine_unfinished_span(e, 0, &len) == 1 && len == 0);
    start = 42;
    CHECK(1063, shanjie_engine_unfinished_span(e, &start, 0) == 1 && start == 0);
  }
  /* A revert through the C ABI: with English mixing on, `o k` (the same column) is the run `ok`, and Space makes the one token. */
  o = 0;
  CHECK(1021, shanjie_engine_set_english(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = type_last(e, "ok");
  CHECK(1022, o != 0 && str_eq(o->preedit, "ok") && o->english_run_utf16_start == 0 && o->english_run_utf16_len == 2);
  shanjie_output_free(o);
  o = 0;
  CHECK(1023, shanjie_engine_key(e, kind_key(2), &o) == 0 && o != 0 && str_eq(o->preedit, "ok") && o->candidate_count == 0 && o->english_run_utf16_len == 0);
  shanjie_output_free(o);
  /* The list set above has `macos` and not `chatgpt`; with the switch off the table is not asked at all. */
  CHECK(2716, enter_commits(e, "ok"));
  CHECK(2717, type(e, "macos") && enter_commits(e, "macos"));
  CHECK(2718, type(e, "chatgpt") && enter_commits(e, "ChatGPT"));
  o = 0;
  CHECK(2719, shanjie_engine_set_english_official_case(e, 0, &o) == 0 && o != 0);
  shanjie_output_free(o);
  CHECK(2720, type(e, "chatgpt") && enter_commits(e, "chatgpt"));
  shanjie_engine_free(e);
  return 0;
}

/* digits (docs/spec/english-mixed.md §13.1): with the switch on, the model and data/lexicon/digits.tsv in the data directory, 2 0 2 6 Enter commits the
 * digits; with the switch off the same keys are the old Zhuyin keys. The behaviour itself is in core/tests/engine_digits.rs. */
static int run_digits(const char *dir, const char *lm) {
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  CHECK(1101, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(1102, shanjie_engine_load_lm(e, lm) == 0);
  CHECK(1103, shanjie_engine_set_english(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1104, type(e, "2026"));
  CHECK(1105, shanjie_engine_key(e, kind_key(3), &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->commit, "2026"));
  shanjie_output_free(o);
  o = 0;
  CHECK(1106, shanjie_engine_set_english(e, 0, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  o = type_last(e, "2");
  CHECK(1107, o != 0 && str_eq(o->preedit, "\xe3\x84\x89")); /* ㄉ */
  shanjie_output_free(o);
  shanjie_engine_free(e);
  return 0;
}

/* fuzzy input (docs/spec/decoder.md §6.2): the codes of set_fuzzy through the header; the behaviour is in
 * core/tests/engine_fuzzy.rs. */
static int run_fuzzy(const char *dir) {
  static ShanjieOutput dummy;
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  CHECK(1101, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(1102, shanjie_engine_set_fuzzy(0, 1, &o) == 1 && o == 0);
  CHECK(1103, shanjie_engine_set_fuzzy(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1104, shanjie_engine_set_fuzzy(e, 64, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(1108, shanjie_engine_set_fuzzy(e, 65, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(1105, shanjie_engine_set_fuzzy(e, 0xffffffffu, &o) == 2 && o == 0);
  CHECK(1106, shanjie_engine_set_fuzzy(e, 31, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  /* bit 5 (one-symbol slips) is a defined bit: 32 and 63 are accepted. */
  CHECK(1109, shanjie_engine_set_fuzzy(e, 32, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1110, shanjie_engine_set_fuzzy(e, 63, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1107, shanjie_engine_set_fuzzy(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  shanjie_engine_free(e);
  return 0;
}

/* third-tone sandhi (docs/spec/decoder.md §6.6): the codes of set_tone3 through the header; the behaviour is in core/tests/engine_tone3.rs. */
static int run_tone3(const char *dir) {
  static ShanjieOutput dummy;
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  CHECK(1301, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(1302, shanjie_engine_set_tone3(0, 1, &o) == 1 && o == 0);
  CHECK(1303, shanjie_engine_set_tone3(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1304, shanjie_engine_set_tone3(e, 2, &o) == 2 && o == 0);
  CHECK(1305, shanjie_engine_set_tone3(e, 0, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1306, shanjie_engine_set_tone3(e, 1, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  shanjie_engine_free(e);
  return 0;
}

/* acg-pack: argument checks of shanjie_engine_new_packs. The behaviour with a pack is in core/tests/engine_pack.rs. */
static int run_packs(const char *dir) {
  ShanjieEngine *e = 0;
  CHECK(701, shanjie_engine_new_packs(0, 0, 0, 0u, &e) == 1 && e == 0);
  CHECK(702, shanjie_engine_new_packs(dir, 0, 0, 1u, &e) == 1 && e == 0); /* a pack without a directory */
  CHECK(703, shanjie_engine_new_packs(dir, 0, dir, (SHANJIE_PACK_ACG | SHANJIE_PACK_QUOTES | SHANJIE_PACK_IT | SHANJIE_PACK_MEME | SHANJIE_PACK_BEAUTY | SHANJIE_PACK_MEDICAL | SHANJIE_PACK_LEGAL | SHANJIE_PACK_ASTRO | SHANJIE_PACK_ACGMEME) << 1, &e) == 2 && e == 0); /* a bit outside the mask (512) */
  CHECK(704, shanjie_engine_new_packs(dir, 4u, 0, 0u, &e) == 2 && e == 0);   /* layout out of range */
  CHECK(7041, shanjie_engine_new_packs(dir, 2u, 0, 0u, &e) == 0 && e != 0);  /* Flypy layout */
  {
    ShanjieOutput *fo = 0;
    CHECK(7042, type(e, "ni"));
    CHECK(7043, shanjie_engine_reset(e, 1, &fo) == 0 && fo != 0 && str_eq(fo->commit, "") && str_eq(fo->preedit, ""));
    shanjie_output_free(fo);
  }
  shanjie_engine_free(e);
  e = 0;
  CHECK(7044, shanjie_engine_new_packs(dir, 3u, 0, 0u, &e) == 0 && e != 0);  /* Pinyin layout */
  {
    ShanjieOutput *po = 0;
    CHECK(7045, type(e, "ni"));
    CHECK(7046, shanjie_engine_page(e, 0, &po) == 2 && po == 0);             /* invalid delta rejected in Pinyin */
    CHECK(7047, shanjie_engine_reset(e, 1, &po) == 0 && po != 0 && str_eq(po->commit, "") && str_eq(po->preedit, ""));
    shanjie_output_free(po);
  }
  shanjie_engine_free(e);
  e = 0;
  CHECK(705, shanjie_engine_new_packs(dir, 0, 0, 0u, &e) == 0 && e != 0);    /* mask 0: packs_dir may be NULL */
  shanjie_engine_free(e);
  e = 0;
  CHECK(706, shanjie_engine_new_packs(dir, 0, "/nonexistent/shanjie-packs", 1u, &e) == 0 && e != 0); /* a missing pack file adds nothing */
  shanjie_engine_free(e);
  e = 0;
  CHECK(707, shanjie_engine_new_packs(dir, 0, "/nonexistent/shanjie-packs", SHANJIE_PACK_ACG | SHANJIE_PACK_QUOTES | SHANJIE_PACK_IT | SHANJIE_PACK_MEME | SHANJIE_PACK_BEAUTY | SHANJIE_PACK_MEDICAL | SHANJIE_PACK_LEGAL | SHANJIE_PACK_ASTRO | SHANJIE_PACK_ACGMEME, &e) == 0 && e != 0); /* all nine bits, no files */
  shanjie_engine_free(e);
  return 0;
}

/* S7c-2a (docs/spec/semantic-rerank.md §7): every new function at least once, through the header. There is no
 * .sjtl here, so a successful run / apply is covered by the child-process tests in ffi.rs; here: the NULL paths, load errors,
 * set_rerank's codes, and take on an engine without a small model (0 with *job NULL). */
static int run_rerank(const char *dir, const char *lm, const char *missing) {
  static ShanjieOutput dummy;
  static ShanjieRerankJob *job_dummy = (ShanjieRerankJob *)&dummy; /* non-NULL sentinel, never dereferenced */
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  ShanjieRerankJob *j = 0;
  CHECK(901, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(902, shanjie_engine_load_tinylm(e, missing) == 3);         /* no n-gram model yet */
  CHECK(903, shanjie_engine_load_tinylm(0, missing) == 1);
  CHECK(904, shanjie_engine_load_tinylm(e, 0) == 1);
  CHECK(905, shanjie_engine_load_lm(e, lm) == 0);
  CHECK(906, shanjie_engine_load_tinylm(e, missing) == 3);         /* missing file */
  CHECK(907, shanjie_engine_set_rerank(0, 1, &o) == 1 && o == 0);
  CHECK(908, shanjie_engine_set_rerank(e, 1, 0) == 1);
  o = &dummy;
  CHECK(909, shanjie_engine_set_rerank(e, 2, &o) == 2 && o == 0);
  CHECK(910, shanjie_engine_set_rerank(e, 1, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(911, type(e, "su3cl3"));
  j = job_dummy;
  CHECK(912, shanjie_engine_rerank_take(e, &j) == 0 && j == 0);    /* no small model: no job */
  j = job_dummy;
  CHECK(913, shanjie_engine_rerank_take(0, &j) == 1 && j == 0);
  CHECK(914, shanjie_engine_rerank_take(e, 0) == 1);
  CHECK(915, shanjie_rerank_run(0) == 1);
  o = &dummy;
  CHECK(916, shanjie_engine_rerank_apply(0, job_dummy, &o) == 1 && o == 0);
  o = &dummy;
  CHECK(917, shanjie_engine_rerank_apply(e, 0, &o) == 1 && o == 0);
  CHECK(918, shanjie_engine_rerank_apply(e, job_dummy, 0) == 1 && SHANJIE_NO_CHANGE == 5);
  shanjie_rerank_free(0);
  /* The prediction row's job (docs/spec/prediction.md §12, docs/spec/c-abi.md §5.5): the same codes as the rerank group, and the setting and the two queries. */
  {
    ShanjiePredJob *pj = (ShanjiePredJob *)&dummy; /* non-NULL sentinel, never dereferenced */
    uint32_t pending = 7;
    uint64_t catch_ups = 7;
    CHECK(919, shanjie_engine_pred_take(e, &pj) == 0 && pj == 0);    /* nothing planned: no job */
    pj = (ShanjiePredJob *)&dummy;
    CHECK(920, shanjie_engine_pred_take(0, &pj) == 1 && pj == 0);
    CHECK(921, shanjie_engine_pred_take(e, 0) == 1);
    CHECK(922, shanjie_pred_run(0) == 1);
    o = &dummy;
    CHECK(923, shanjie_engine_pred_apply(0, (ShanjiePredJob *)&dummy, &o) == 1 && o == 0);
    o = &dummy;
    CHECK(924, shanjie_engine_pred_apply(e, 0, &o) == 1 && o == 0);
    CHECK(925, shanjie_engine_pred_apply(e, (ShanjiePredJob *)&dummy, 0) == 1);
    CHECK(926, shanjie_engine_set_pred_async(0, 1) == 1 && shanjie_engine_set_pred_async(e, 2) == 2 && shanjie_engine_set_pred_async(e, 0) == 0);
    CHECK(927, shanjie_engine_pred_pending(e, &pending) == 0 && pending == 0 && shanjie_engine_pred_pending(0, &pending) == 1 && shanjie_engine_pred_pending(e, 0) == 1);
    CHECK(929, shanjie_engine_set_pred_model(0, 1) == 1 && shanjie_engine_set_pred_model(e, 2) == 2 && shanjie_engine_set_pred_model(e, 1) == 0 && shanjie_engine_set_pred_model(e, 0) == 0);
    CHECK(928, shanjie_engine_pred_catch_ups(e, &catch_ups) == 0 && catch_ups == 0 && shanjie_engine_pred_catch_ups(0, &catch_ups) == 1 && shanjie_engine_pred_catch_ups(e, 0) == 1);
    shanjie_pred_free(0);
  }
  shanjie_engine_free(e);
  return 0;
}

/* Rerank strength (docs/spec/semantic-rerank.md §7): both new functions through the header. No .sjtl here: the
 * levels themselves are covered by ffi.rs `child_rerank_level`; here the codes and the mask without a small model. */
static int run_rerank_level(const char *dir, const char *lm) {
  static ShanjieOutput dummy;
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  uint32_t m = 99u;
  CHECK(951, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(952, shanjie_engine_rerank_levels(e, &m) == 0 && m == 0u);   /* no small model */
  CHECK(953, shanjie_engine_rerank_levels(0, &m) == 1);
  CHECK(954, shanjie_engine_rerank_levels(e, 0) == 1);
  o = &dummy;
  CHECK(955, shanjie_engine_set_rerank_level(0, 1, &o) == 1 && o == 0);
  CHECK(956, shanjie_engine_set_rerank_level(e, 1, 0) == 1);
  o = &dummy;
  CHECK(957, shanjie_engine_set_rerank_level(e, 3, &o) == 2 && o == 0);
  CHECK(958, shanjie_engine_set_rerank_level(e, 2, &o) == 0 && o != 0 && o->handled == 1); /* remembered without a model */
  shanjie_output_free(o);
  o = 0;
  CHECK(959, shanjie_engine_load_lm(e, lm) == 0);
  m = 99u;
  CHECK(960, shanjie_engine_rerank_levels(e, &m) == 0 && m == 0u);
  /* load_colloquial (docs/spec/semantic-rerank.md §4): the codes; a successful load is covered by core/tests/engine_colloquial.rs. */
  CHECK(961, shanjie_engine_load_colloquial(0, "/nonexistent/shanjie-missing.sjlm") == 1);
  CHECK(962, shanjie_engine_load_colloquial(e, 0) == 1);
  CHECK(963, shanjie_engine_load_colloquial(e, "/nonexistent/shanjie-missing.sjlm") == 3);
  /* set_rerank_threads/rerank_threads (docs/spec/semantic-rerank.md §2.4): 1 by default; 4 builds the row-split pool; any other value is 2,
     state unchanged; the read-back is the value in force. */
  m = 99u;
  CHECK(12107, shanjie_engine_rerank_threads(e, &m) == 0 && m == 1u);
  CHECK(12108, shanjie_engine_rerank_threads(0, &m) == 1);
  CHECK(12109, shanjie_engine_rerank_threads(e, 0) == 1);
  CHECK(12110, shanjie_engine_set_rerank_threads(0, 4) == 1);
  CHECK(12111, shanjie_engine_set_rerank_threads(e, 2) == 2);
  m = 99u;
  CHECK(12112, shanjie_engine_rerank_threads(e, &m) == 0 && m == 1u);
  CHECK(12113, shanjie_engine_set_rerank_threads(e, 4) == 0);
  m = 99u;
  CHECK(12114, shanjie_engine_rerank_threads(e, &m) == 0 && m == 4u);
  CHECK(12115, shanjie_engine_set_rerank_threads(e, 1) == 0);
  m = 99u;
  CHECK(12116, shanjie_engine_rerank_threads(e, &m) == 0 && m == 1u);
  shanjie_engine_free(e);
  return 0;
}

/* Shared parts (docs/spec/c-abi.md §5.4): share, new_shared and shared_free through the header. The failure after the lexicon is built
 * (a file gone) is covered by ffi.rs `share_and_new_shared_through_the_c_abi`, which can copy the data folder; here: the codes, a build, and
 * that the built engine types after the source is freed. */
static int run_share(const char *dir, const char *lm) {
  static char dummy; /* non-NULL sentinel, never dereferenced */
  ShanjieEngine *src = 0, *ne = 0;
  ShanjieShared *sh = 0;
  ShanjieOutput *o = 0;
  CHECK(1201, shanjie_engine_new(dir, 0, &src) == 0 && src != 0);
  sh = (ShanjieShared *)&dummy;
  CHECK(1202, shanjie_engine_share(src, &sh) == 3 && sh == 0);          /* no n-gram model: nothing to share */
  CHECK(1203, shanjie_engine_load_lm(src, lm) == 0);
  sh = (ShanjieShared *)&dummy;
  CHECK(1204, shanjie_engine_share(0, &sh) == 1 && sh == 0);
  CHECK(1205, shanjie_engine_share(src, 0) == 1);
  CHECK(1206, shanjie_engine_share(src, &sh) == 0 && sh != 0);
  ne = (ShanjieEngine *)&dummy;
  CHECK(1207, shanjie_engine_new_shared(0, 0, 0, 0, &ne) == 1 && ne == 0);
  ne = (ShanjieEngine *)&dummy;
  CHECK(1208, shanjie_engine_new_shared(sh, 0, 0, 1u, &ne) == 1 && ne == 0);   /* a mask with no packs_dir */
  CHECK(1209, shanjie_engine_new_shared(sh, 0, 0, 0, 0) == 1);
  ne = (ShanjieEngine *)&dummy;
  CHECK(1210, shanjie_engine_new_shared(sh, 4, 0, 0, &ne) == 2 && ne == 0);    /* layout out of range */
  CHECK(12101, shanjie_engine_new_shared(sh, 2, 0, 0, &ne) == 0 && ne != 0);   /* Flypy layout */
  {
    ShanjieOutput *fo = 0;
    CHECK(12102, type(ne, "ni"));
    CHECK(12103, shanjie_engine_reset(ne, 1, &fo) == 0 && fo != 0 && str_eq(fo->commit, "") && str_eq(fo->preedit, ""));
    shanjie_output_free(fo);
  }
  shanjie_engine_free(ne);
  ne = 0;
  CHECK(12104, shanjie_engine_new_shared(sh, 3, 0, 0, &ne) == 0 && ne != 0);   /* Pinyin layout */
  {
    ShanjieOutput *po = 0;
    CHECK(12105, type(ne, "ni"));
    CHECK(12106, shanjie_engine_reset(ne, 1, &po) == 0 && po != 0 && str_eq(po->commit, "") && str_eq(po->preedit, ""));
    shanjie_output_free(po);
  }
  shanjie_engine_free(ne);
  ne = 0;
  ne = (ShanjieEngine *)&dummy;
  CHECK(1211, shanjie_engine_new_shared(sh, 0, "/nonexistent/shanjie-packs", 512u, &ne) == 2 && ne == 0); /* an unknown pack bit (32, 64, 128 and 256 are the medical, legal, astro and acgmeme packs) */
  ne = (ShanjieEngine *)&dummy;
  CHECK(1212, shanjie_engine_new_shared(sh, 0, 0, 0, &ne) == 0 && ne != 0);
  shanjie_engine_free(src);                                              /* the handle outlives the source */
  CHECK(1213, type(ne, "su3cl3"));
  CHECK(1214, shanjie_engine_key(ne, kind_key(3), &o) == 0 && o != 0 && str_eq(o->commit, "\xe4\xbd\xa0\xe5\xa5\xbd")); /* 你好 */
  shanjie_output_free(o);
  shanjie_engine_free(ne);
  ne = 0;
  CHECK(1215, shanjie_engine_new_shared(sh, 0, "/nonexistent/shanjie-packs", SHANJIE_PACK_ACG | SHANJIE_PACK_BEAUTY, &ne) == 0 && ne != 0); /* no pack files */
  shanjie_engine_free(ne);
  shanjie_shared_free(sh);
  shanjie_shared_free(0);
  return 0;
}

/* engine_set_layout (docs/spec/c-abi.md §4.2): the codes, and 你好 typed on one engine in each layout after a switch. */
static int run_set_layout(const char *dir, const char *lm) {
  static const struct { uint32_t layout; const char *keys; uint32_t close; } turns[] = {
      {1u, "ne3hz3", 3u}, {2u, "nihk", 2u}, {3u, "nihao", 2u}, {0u, "su3cl3", 3u}, {3u, "nihao", 2u}, {2u, "nihk", 2u}, {1u, "ne3hz3", 3u}};
  static ShanjieOutput dummy; /* non-NULL sentinel, never dereferenced */
  ShanjieEngine *e = 0;
  ShanjieOutput *o = &dummy;
  int i;
  CHECK(1801, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(1802, shanjie_engine_load_lm(e, lm) == 0);
  CHECK(1803, shanjie_engine_set_layout(0, 1u, &o) == 1 && o == 0);
  CHECK(1804, shanjie_engine_set_layout(e, 1u, 0) == 1);
  CHECK(1805, type(e, "su3"));
  o = &dummy;
  CHECK(1806, shanjie_engine_set_layout(e, 4u, &o) == 2 && o == 0);
  CHECK(1807, shanjie_engine_set_layout(e, 0u, &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, "\xe4\xbd\xa0")); /* 你: kept */
  shanjie_output_free(o);
  o = 0;
  for (i = 0; i < 7; i++) {
    CHECK(1810 + i, shanjie_engine_set_layout(e, turns[i].layout, &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, "") && str_eq(o->commit, ""));
    shanjie_output_free(o);
    o = 0;
    CHECK(1820 + i, type(e, turns[i].keys));
    CHECK(1830 + i, shanjie_engine_key(e, kind_key(turns[i].close), &o) == 0 && o != 0 && str_eq(o->commit, "\xe4\xbd\xa0\xe5\xa5\xbd")); /* 你好 */
    shanjie_output_free(o);
    o = 0;
  }
  CHECK(1840, type(e, "ne3"));
  CHECK(1841, shanjie_engine_set_layout(e, 2u, &o) == 0 && o != 0 && str_eq(o->preedit, "") && str_eq(o->commit, "")); /* dropped, not sent */
  shanjie_output_free(o);
  shanjie_engine_free(e); /* the thread of the last switch may still run */
  return 0;
}

/* Partial half-width punctuation (docs/spec/keys-and-composition.md §8.1): constants, codes, Shift+` -> ~, restore 0 -> ～. */
static int run_half_punct(const char *dir) {
  static ShanjieOutput dummy;
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  ShanjieKey sk = {1u, (uint32_t)(unsigned char)'`', 1u};
  CHECK(1216, SHANJIE_HALF_PUNCT_DEFAULT_MASK == 0x006099FFu && SHANJIE_HALF_PUNCT_ALL_MASK == 0x07FFFFFFu);
  CHECK(1217, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  o = &dummy;
  CHECK(1218, shanjie_engine_set_half_punct(0, 1u, &o) == 1 && o == 0);
  CHECK(1219, shanjie_engine_set_half_punct(e, 1u, 0) == 1);
  o = &dummy;
  CHECK(1220, shanjie_engine_set_half_punct(e, SHANJIE_HALF_PUNCT_ALL_MASK + 1u, &o) == 2 && o == 0);
  CHECK(1221, shanjie_engine_set_half_punct(e, SHANJIE_HALF_PUNCT_DEFAULT_MASK, &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, "") && str_eq(o->commit, ""));
  shanjie_output_free(o);
  o = 0;
  CHECK(1222, shanjie_engine_key(e, sk, &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, "~") && str_eq(o->commit, ""));
  shanjie_output_free(o);
  o = 0;
  o = &dummy;
  CHECK(1223, shanjie_engine_set_half_punct(e, SHANJIE_HALF_PUNCT_ALL_MASK + 1u, &o) == 2 && o == 0);
  CHECK(1224, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1225, shanjie_engine_set_half_punct(e, 0u, &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, "") && str_eq(o->commit, ""));
  shanjie_output_free(o);
  o = 0;
  CHECK(1226, shanjie_engine_key(e, sk, &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, "\xef\xbd\x9e") && str_eq(o->commit, ""));
  shanjie_output_free(o);
  shanjie_engine_free(e);
  return 0;
}

/* WIN-W8-CORE: active_span_utf16_start/len, shanjie_engine_set_vertical_expand (3-column expand), shanjie_engine_page. */
static int run_w8_core(const char *dir) {
  static ShanjieOutput dummy;
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  uint32_t total = 0;
  CHECK(1301, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(1302, shanjie_engine_reset(e, 1, &o) == 0 && o != 0 && o->active_span_utf16_start == 0u && o->active_span_utf16_len == 0u);
  shanjie_output_free(o);
  o = &dummy;
  CHECK(1303, shanjie_engine_set_vertical_expand(0, 1, &o) == 1 && o == 0);
  CHECK(1304, shanjie_engine_set_vertical_expand(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1305, shanjie_engine_set_vertical_expand(e, -1, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(1306, shanjie_engine_set_vertical_expand(e, 2, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(1307, shanjie_engine_page(0, 1, &o) == 1 && o == 0);
  CHECK(1308, shanjie_engine_page(e, 1, 0) == 1);
  o = &dummy;
  CHECK(1309, shanjie_engine_page(e, 0, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(1310, shanjie_engine_page(e, 2, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(1311, shanjie_engine_page(e, -2, &o) == 2 && o == 0);
  o = 0;
  CHECK(1312, shanjie_engine_page(e, 1, &o) == 0 && o != 0 && o->handled == 0);
  shanjie_output_free(o);
  o = 0;
  /* active_span: unigram multi-char word, then pending syllable at cursor */
  o = type_last(e, "su3cl3");
  CHECK(1313, o != 0 && o->active_span_utf16_start == 0u && o->active_span_utf16_len == 2u);
  shanjie_output_free(o);
  o = 0;
  CHECK(1314, shanjie_engine_key(e, ch_key('c'), &o) == 0 && o != 0 && o->active_span_utf16_start == 2u && o->active_span_utf16_len == 1u);
  shanjie_output_free(o);
  o = 0;
  CHECK(1315, shanjie_engine_key(e, kind_key(6u), &o) == 0 && o != 0 && o->active_span_utf16_start == 0u && o->active_span_utf16_len == 2u); /* ESC */
  shanjie_output_free(o);
  o = 0;
  CHECK(1316, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  /* Horizontal collapsed & 5x9 grid page() */
  CHECK(1317, type(e, "g4"));
  CHECK(1318, shanjie_engine_key(e, kind_key(2u), &o) == 0 && o != 0); /* SPACE */
  total = o->candidate_total;
  CHECK(1319, total > 27u && o->candidate_columns == 0u && o->candidate_first == 0u && o->active_span_utf16_start == 0u && o->active_span_utf16_len == 1u);
  shanjie_output_free(o);
  o = 0;
  CHECK(1320, shanjie_engine_page(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->candidate_first == 9u && o->candidate_selected == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1321, shanjie_engine_page(e, -1, &o) == 0 && o != 0 && o->handled == 1 && o->candidate_first == 0u && o->candidate_selected == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1322, shanjie_engine_key(e, kind_key(10u), &o) == 0 && o != 0 && o->candidate_columns == 9u); /* DOWN -> 5x9 grid */
  shanjie_output_free(o);
  o = 0;
  CHECK(1323, shanjie_engine_page(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->candidate_first == (total > 45u ? 45u : 0u) && o->candidate_selected == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1324, shanjie_engine_page(e, -1, &o) == 0 && o != 0 && o->handled == 1 && o->candidate_first == 0u && o->candidate_selected == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1325, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  /* Vertical 3-column expand & page & pick */
  CHECK(1326, shanjie_engine_set_candidate_vertical(e, 1u, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1327, shanjie_engine_set_key_scheme(e, 1u, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1328, shanjie_engine_set_vertical_expand(e, 1, &o) == 0 && o != 0 && o->handled == 1);
  shanjie_output_free(o);
  o = 0;
  CHECK(1329, type(e, "g4"));
  CHECK(1330, shanjie_engine_key(e, kind_key(10u), &o) == 0 && o != 0); /* DOWN opens vertical */
  CHECK(1331, o->candidate_vertical == 1u && o->candidate_columns == 0u && o->candidate_first == 0u && o->candidate_count == 9u);
  shanjie_output_free(o);
  o = 0;
  CHECK(1332, shanjie_engine_key(e, kind_key(13u), &o) == 0 && o != 0); /* TAB expands to 3x9 */
  CHECK(1333, o->candidate_vertical == 1u && o->candidate_columns == 3u && o->candidate_first == 0u && o->candidate_count == 27u);
  shanjie_output_free(o);
  o = 0;
  CHECK(1334, shanjie_engine_page(e, 1, &o) == 0 && o != 0 && o->handled == 1 && o->candidate_columns == 3u && o->candidate_first == 27u && o->candidate_selected == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1335, shanjie_engine_page(e, -1, &o) == 0 && o != 0 && o->handled == 1 && o->candidate_columns == 3u && o->candidate_first == 0u && o->candidate_selected == 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1336, shanjie_engine_pick(e, 20u, &o) == 0 && o != 0 && o->handled == 1 && o->candidate_count == 0u && o->candidate_columns == 0u);
  shanjie_output_free(o);
  o = 0;
  CHECK(1337, shanjie_engine_reset(e, 1, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  /* Turning off vertical_expand restores collapsed Tab behavior */
  CHECK(1338, shanjie_engine_set_vertical_expand(e, 0, &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1339, type(e, "g4"));
  CHECK(1340, shanjie_engine_key(e, kind_key(10u), &o) == 0 && o != 0);
  shanjie_output_free(o);
  o = 0;
  CHECK(1341, shanjie_engine_key(e, kind_key(13u), &o) == 0 && o != 0); /* TAB eaten when expand=0 */
  CHECK(1342, o->candidate_vertical == 1u && o->candidate_columns == 0u && o->candidate_count == 9u);
  shanjie_output_free(o);
  shanjie_engine_free(e);
  return 0;
}

/* SHUANGPIN-SCHEME-1: shanjie_shuangpin_validate, shanjie_engine_set_shuangpin_scheme, shanjie_engine_set_shuangpin_custom. */
static int run_shuangpin_scheme(const char *dir) {
  static ShanjieOutput dummy;
  static const char custom_json[] =
      "{\"format\":\"shanjie.shuangpin.v1\",\"initials\":{\"n\":\"\xe3\x84\x8b\",\"h\":\"\xe3\x84\x8f\",\"q\":\"\xe3\x84\x85\"},"
      "\"zero_starts\":[\"o\"],\"pairs\":{\"ni\":[\"\xe3\x84\x8b\xe3\x84\xa7\"],"
      "\"hk\":[\"\xe3\x84\x8f\xe3\x84\xa0\"],\"q;\":[\"\xe3\x84\x85\xe3\x84\xa7\xe3\x84\xa5\"]}}";
  static const char bad_json[] = "{\"format\":\"shanjie.shuangpin.v1\",\"unknown\":1}";
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  size_t custom_len = sizeof(custom_json) - 1u;
  size_t bad_len = sizeof(bad_json) - 1u;
  size_t size_max = (size_t)-1;

  CHECK(1401, shanjie_shuangpin_validate(0, 0u) == 1);
  CHECK(1402, shanjie_shuangpin_validate(0, size_max) == 1);
  CHECK(1403, shanjie_shuangpin_validate((const uint8_t *)custom_json, 0u) == 2);
  CHECK(1404, shanjie_shuangpin_validate((const uint8_t *)custom_json, (size_t)SHANJIE_SHUANGPIN_MAX_BYTES + 1u) == 2);
  CHECK(1405, shanjie_shuangpin_validate((const uint8_t *)custom_json, size_max) == 2);
  CHECK(1406, shanjie_shuangpin_validate((const uint8_t *)bad_json, bad_len) == 2);
  CHECK(1407, shanjie_shuangpin_validate((const uint8_t *)custom_json, custom_len) == 0);

  CHECK(1408, shanjie_engine_new(dir, 2u, &e) == 0 && e != 0);
  o = &dummy;
  CHECK(1409, shanjie_engine_set_shuangpin_scheme(0, SHANJIE_SHUANGPIN_MICROSOFT, &o) == 1 && o == 0);
  CHECK(1410, shanjie_engine_set_shuangpin_scheme(e, SHANJIE_SHUANGPIN_MICROSOFT, 0) == 1);
  o = &dummy;
  CHECK(1411, shanjie_engine_set_shuangpin_scheme(e, 2u, &o) == 2 && o == 0);

  o = &dummy;
  CHECK(1412, shanjie_engine_set_shuangpin_custom(0, (const uint8_t *)custom_json, custom_len, &o) == 1 && o == 0);
  o = &dummy;
  CHECK(1413, shanjie_engine_set_shuangpin_custom(e, 0, custom_len, &o) == 1 && o == 0);
  CHECK(1414, shanjie_engine_set_shuangpin_custom(e, (const uint8_t *)custom_json, custom_len, 0) == 1);
  o = &dummy;
  CHECK(1415, shanjie_engine_set_shuangpin_custom(e, (const uint8_t *)custom_json, size_max, &o) == 2 && o == 0);

  /* Default Microsoft Double Pinyin: nihk -> 你好; invalid custom preserves composition. */
  o = type_last(e, "nihk");
  CHECK(1416, o != 0 && str_eq(o->preedit, "\xe4\xbd\xa0\xe5\xa5\xbd"));
  shanjie_output_free(o);
  o = &dummy;
  CHECK(1417, shanjie_engine_set_shuangpin_custom(e, (const uint8_t *)bad_json, bad_len, &o) == 2 && o == 0);
  CHECK(1418, shanjie_engine_key(e, kind_key(2u), &o) == 0 && o != 0 && str_eq(o->commit, "\xe4\xbd\xa0\xe5\xa5\xbd"));
  shanjie_output_free(o);

  /* Built-in GB/T 34947-2017 (scheme_id = 1): nihc -> 你好. */
  o = 0;
  CHECK(1419, shanjie_engine_set_shuangpin_scheme(e, SHANJIE_SHUANGPIN_GB, &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, ""));
  shanjie_output_free(o);
  o = type_last(e, "nihc");
  CHECK(1420, o != 0 && str_eq(o->preedit, "\xe4\xbd\xa0\xe5\xa5\xbd"));
  shanjie_output_free(o);

  /* Custom JSON with semicolon final: q; (q = ㄅ here; both built-ins read q as ㄑ) decodes ㄅㄧㄥ and clears prior composition. */
  o = 0;
  CHECK(1421, shanjie_engine_set_shuangpin_custom(e, (const uint8_t *)custom_json, custom_len, &o) == 0 && o != 0 && str_eq(o->preedit, ""));
  shanjie_output_free(o);
  o = type_last(e, "q;");
  CHECK(1422, o != 0 && o->handled == 1 && o->candidate_count >= 1 && has_cand(o, "\xe4\xb8\xa6") && !str_eq(o->preedit, "q;"));
  shanjie_output_free(o);

  shanjie_engine_free(e);
  return 0;
}

/* NUMPAD-1: KeyKind::Keypad = 16 ABI checks (empty passthrough, composing literal, invalid ch/kind). */
static int run_keypad(const char *dir) {
  ShanjieEngine *e = 0;
  ShanjieOutput dummy;
  ShanjieOutput *o = 0;
  ShanjieKey bad;
  CHECK(1501, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);

  /* Invalid kind 17 and invalid keypad chars return SHANJIE_ERR_INVALID (2) with *out == NULL. */
  o = &dummy;
  bad.kind = 17u; bad.ch = (uint32_t)'1'; bad.modifiers = 0u;
  CHECK(1502, shanjie_engine_key(e, bad, &o) == 2 && o == 0);
  o = &dummy;
  bad.kind = 16u; bad.ch = 0u; bad.modifiers = 0u;
  CHECK(1503, shanjie_engine_key(e, bad, &o) == 2 && o == 0);
  o = &dummy;
  bad.kind = 16u; bad.ch = (uint32_t)'a'; bad.modifiers = 0u;
  CHECK(1504, shanjie_engine_key(e, bad, &o) == 2 && o == 0);
  o = &dummy;
  bad.kind = 16u; bad.ch = 0xD800u; bad.modifiers = 0u;
  CHECK(1505, shanjie_engine_key(e, bad, &o) == 2 && o == 0);
  o = &dummy;
  bad.kind = 16u; bad.ch = 0x110000u; bad.modifiers = 0u;
  CHECK(1506, shanjie_engine_key(e, bad, &o) == 2 && o == 0);

  /* Empty composition: keypad '1' passes through (handled == 0). */
  o = 0;
  CHECK(1507, shanjie_engine_key(e, kp_key('1'), &o) == 0 && o != 0 && o->handled == 0 && str_eq(o->commit, "") && str_eq(o->preedit, ""));
  shanjie_output_free(o);

  /* Composing 你好 + keypad '1' + '.' + '5' stays inside underline and commits in order on Enter. */
  CHECK(1508, type(e, "su3cl3"));
  o = 0;
  CHECK(1509, shanjie_engine_key(e, kp_key('1'), &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->commit, "") && str_eq(o->preedit, "\xe4\xbd\xa0\xe5\xa5\xbd" "1"));
  shanjie_output_free(o);
  o = 0;
  CHECK(1510, shanjie_engine_key(e, kp_key('.'), &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, "\xe4\xbd\xa0\xe5\xa5\xbd" "1."));
  shanjie_output_free(o);
  o = 0;
  CHECK(1511, shanjie_engine_key(e, kp_key('5'), &o) == 0 && o != 0 && o->handled == 1 && str_eq(o->preedit, "\xe4\xbd\xa0\xe5\xa5\xbd" "1.5"));
  shanjie_output_free(o);
  CHECK(1512, enter_commits(e, "\xe4\xbd\xa0\xe5\xa5\xbd" "1.5"));

  shanjie_engine_free(e);
  return 0;
}

static int run_trim_memory(const char *dir, const char *lm) {
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  /* NULL -> 1 */
  CHECK(1601, shanjie_engine_trim_memory(0) == 1);
  CHECK(1602, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(1603, shanjie_engine_load_lm(e, lm) == 0);
  /* Idle trim -> 0 */
  CHECK(1604, shanjie_engine_trim_memory(e) == 0);
  /* Mid-composition trim -> 0 and composition stays intact and commits cleanly. */
  CHECK(1605, type(e, "su3cl3"));
  CHECK(1606, shanjie_engine_trim_memory(e) == 0);
  CHECK(1607, enter_commits(e, "\xe4\xbd\xa0\xe5\xa5\xbd"));
  /* Idle trim after commit -> 0 and subsequent decode still works. */
  CHECK(1608, shanjie_engine_trim_memory(e) == 0);
  o = type_last(e, "su3cl3");
  CHECK(1609, o != 0 && str_eq(o->preedit, "\xe4\xbd\xa0\xe5\xa5\xbd"));
  shanjie_output_free(o);
  CHECK(1610, enter_commits(e, "\xe4\xbd\xa0\xe5\xa5\xbd"));
  shanjie_engine_free(e);
  return 0;
}

static int run_insert_symbol(const char *dir) {
  static ShanjieOutput dummy;
  ShanjieEngine *e = 0;
  ShanjieOutput *o = 0;
  const uint8_t comma[3] = {0xef, 0xbc, 0x8c}; /* ， */
  const uint8_t emoji[4] = {0xf0, 0x9f, 0x98, 0x80}; /* 😀 */
  const uint8_t bidi[3] = {0xe2, 0x80, 0xae}; /* U+202E */
  CHECK(1701, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  /* NULL checks -> 1, *out set to NULL */
  o = &dummy;
  CHECK(1702, shanjie_engine_insert_symbol(0, comma, 3, &o) == 1 && o == 0);
  o = &dummy;
  CHECK(1703, shanjie_engine_insert_symbol(e, 0, 3, &o) == 1 && o == 0);
  CHECK(1704, shanjie_engine_insert_symbol(e, comma, 3, 0) == 1);
  /* Invalid lengths / control / BiDi -> 2, *out set to NULL */
  o = &dummy;
  CHECK(1705, shanjie_engine_insert_symbol(e, comma, 0, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(1706, shanjie_engine_insert_symbol(e, comma, 33, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(1707, shanjie_engine_insert_symbol(e, comma, (size_t)-1, &o) == 2 && o == 0);
  o = &dummy;
  CHECK(1708, shanjie_engine_insert_symbol(e, bidi, 3, &o) == 2 && o == 0);
  /* S0 direct commit (comma + emoji) */
  CHECK(1709, shanjie_engine_insert_symbol(e, comma, 3, &o) == 0 && o != 0);
  CHECK(1710, o->handled == 1 && str_eq(o->commit, "\xef\xbc\x8c") && str_eq(o->preedit, ""));
  shanjie_output_free(o);
  o = 0;
  CHECK(1711, shanjie_engine_insert_symbol(e, emoji, 4, &o) == 0 && o != 0);
  CHECK(1712, o->handled == 1 && str_eq(o->commit, "\xf0\x9f\x98\x80") && str_eq(o->preedit, ""));
  shanjie_output_free(o);
  o = 0;
  /* S2 composing insert at cursor */
  CHECK(1713, type(e, "su3"));
  CHECK(1714, shanjie_engine_insert_symbol(e, comma, 3, &o) == 0 && o != 0);
  CHECK(1715, o->handled == 1 && str_eq(o->commit, "") && str_eq(o->preedit, "\xe4\xbd\xa0\xef\xbc\x8c"));
  shanjie_output_free(o);
  CHECK(1716, enter_commits(e, "\xe4\xbd\xa0\xef\xbc\x8c"));
  shanjie_engine_free(e);
  return 0;
}

static int run_s1s6_core(const char *dir, const char *lm, const char *store) {
  static ShanjieUserWordsImportResult imp_dummy;
  static ShanjieInspectResult insp_dummy;
  ShanjieEngine *e = 0;
  ShanjieUserWordsImportResult *imp = 0;
  ShanjieInspectResult *insp = 0;
  const char *tsv = "\xe3\x84\xa9\xe3\x84\x9d\xcb\x8b \xe3\x84\x92\xe3\x84\xa7\xe3\x84\xa3\t\xe9\x96\xb1\xe5\xbf\x83\n"; /* ㄩㄝˋ ㄒㄧㄣ\t閱心 */
  size_t tsv_len = 0;
  const char *q = "\xe3\x84\xa7\xcb\x8b \xe3\x84\x95\xe3\x84\xa1\xcb\x87"; /* ㄧˋ ㄕㄡˇ */
  size_t q_len = 0;
  while (tsv[tsv_len]) tsv_len++;
  while (q[q_len]) q_len++;

  shanjie_user_words_import_free(0);
  shanjie_inspect_free(0);

  CHECK(1801, shanjie_engine_new(dir, 0, &e) == 0 && e != 0);
  CHECK(1802, shanjie_engine_load_lm(e, lm) == 0);

  imp = &imp_dummy;
  CHECK(1803, shanjie_engine_user_words_import(0, (const uint8_t *)tsv, tsv_len, SHANJIE_IMPORT_FORMAT_AUTO, SHANJIE_IMPORT_COLS_AUTO, 1u, &imp) == 1 && imp == 0);
  imp = &imp_dummy;
  CHECK(1804, shanjie_engine_user_words_import(e, (const uint8_t *)tsv, 0u, SHANJIE_IMPORT_FORMAT_AUTO, SHANJIE_IMPORT_COLS_AUTO, 1u, &imp) == 2 && imp == 0);

  if (store != 0) {
    CHECK(1805, shanjie_engine_user_words_open(e, store) == 0);
    imp = 0;
    CHECK(1806, shanjie_engine_user_words_import(e, (const uint8_t *)tsv, tsv_len, SHANJIE_IMPORT_FORMAT_TSV, SHANJIE_IMPORT_COLS_READING_WORD, 1u, &imp) == 0 && imp != 0);
    CHECK(1807, imp->valid_new == 1u && imp->applied == 0u && imp->error_count == 0u && imp->errors == 0);
    shanjie_user_words_import_free(imp);

    imp = 0;
    CHECK(1808, shanjie_engine_user_words_import(e, (const uint8_t *)tsv, tsv_len, SHANJIE_IMPORT_FORMAT_TSV, SHANJIE_IMPORT_COLS_READING_WORD, 0u, &imp) == 0 && imp != 0);
    CHECK(1809, imp->valid_new == 1u && imp->applied == 1u && imp->error_count == 0u && imp->errors == 0);
    shanjie_user_words_import_free(imp);
    CHECK(1815, shanjie_engine_user_words_clear(e) == 0);
  }

  insp = &insp_dummy;
  CHECK(1810, shanjie_engine_inspect_reading(0, (const uint8_t *)q, q_len, 0, 0, &insp) == 1 && insp == 0);
  insp = &insp_dummy;
  CHECK(1811, shanjie_engine_inspect_reading(e, (const uint8_t *)q, SHANJIE_INSPECT_MAX_QUERY_BYTES + 1u, 0, 0, &insp) == 2 && insp == 0);

  insp = 0;
  CHECK(1812, shanjie_engine_inspect_reading(e, (const uint8_t *)q, q_len, 0, 0, &insp) == 0 && insp != 0);
  CHECK(1813, insp->group_count == 1u && insp->groups != 0 && insp->groups[0].candidate_count > 0u && insp->groups[0].candidates != 0);
  CHECK(1814, insp->groups[0].candidates[0].rank == 1u && insp->groups[0].candidates[0].context_match <= SHANJIE_CTX_NEW_WORD);
  shanjie_inspect_free(insp);

  shanjie_engine_free(e);
  return 0;
}

int main(int argc, char **argv) {
  int rc;
  if (argc != 3 && argc != 4) return 2;
  rc = run(argv[1], 0, "su3cl3", "su3", 100);
  if (rc == 0) rc = run(argv[1], 1, "ne3hz3", "ne3", 200);
  if (rc == 0) rc = run_lm(argv[1], argv[2], "/nonexistent/shanjie-missing.sjlm");
  if (rc == 0) rc = run_punct(argv[1]);
  if (rc == 0) rc = run_grid(argv[1]);
  if (rc == 0) rc = run_learn(argv[1], argc == 4 ? argv[3] : 0);
  if (rc == 0) rc = run_packs(argv[1]);
  if (rc == 0) rc = run_rerank(argv[1], argv[2], "/nonexistent/shanjie-missing.sjtl");
  if (rc == 0) rc = run_rerank_level(argv[1], argv[2]);
  if (rc == 0) rc = run_english(argv[1]);
  if (rc == 0) rc = run_digits(argv[1], argv[2]);
  if (rc == 0) rc = run_fuzzy(argv[1]);
  if (rc == 0) rc = run_tone3(argv[1]);
  if (rc == 0) rc = run_share(argv[1], argv[2]);
  if (rc == 0) rc = run_set_layout(argv[1], argv[2]);
  if (rc == 0) rc = run_half_punct(argv[1]);
  if (rc == 0) rc = run_w8_core(argv[1]);
  if (rc == 0) rc = run_shuangpin_scheme(argv[1]);
  if (rc == 0) rc = run_keypad(argv[1]);
  if (rc == 0) rc = run_trim_memory(argv[1], argv[2]);
  if (rc == 0) rc = run_insert_symbol(argv[1]);
  if (rc == 0) rc = run_user_words(argv[1], argv[2], argc == 4 ? argv[3] : 0);
  if (rc == 0) rc = run_s1s6_core(argv[1], argv[2], argc == 4 ? argv[3] : 0);
  shanjie_engine_free(0);
  shanjie_output_free(0);
  if (rc != 0) {
    printf("%d\n", rc); /* the check number only, never string contents */
    return 1;
  }
  return 0;
}
