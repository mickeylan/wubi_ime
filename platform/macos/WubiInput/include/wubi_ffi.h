#ifndef WUBI_FFI_H
#define WUBI_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct WubiEngine WubiEngine;
typedef struct WubiLexicon WubiLexicon;
typedef struct WubiMix WubiMix;

enum {
    WUBI_OUTCOME_CONSUMED = 1,
    WUBI_OUTCOME_CANCELLED = 2,
    WUBI_OUTCOME_CHANGED = 4,
};

WubiLexicon *wubi_lexicon_load(const char *yaml_path, char *error, size_t error_len);
bool wubi_lexicon_set_user_table(WubiLexicon *lexicon, const char *path, char *error, size_t error_len);
bool wubi_lexicon_poll_user_table(WubiLexicon *lexicon, bool force);
void wubi_lexicon_free(WubiLexicon *lexicon);

WubiMix *wubi_mix_load(const WubiLexicon *lexicon, const char *pinyin_path, char *error, size_t error_len);
bool wubi_mix_rebuild(WubiMix *mix, const WubiLexicon *lexicon);
size_t wubi_mix_word_count(const WubiMix *mix);
void wubi_mix_free(WubiMix *mix);

WubiEngine *wubi_engine_new(const char *yaml_path, char *error, size_t error_len);
WubiEngine *wubi_engine_new_with_lexicon(const WubiLexicon *lexicon);
bool wubi_engine_replace_lexicon(WubiEngine *engine, const WubiLexicon *lexicon);
bool wubi_engine_set_mix(WubiEngine *engine, const WubiMix *mix);
void wubi_engine_free(WubiEngine *engine);

uint32_t wubi_engine_config_value(WubiEngine *engine, const char *key);
bool wubi_engine_config_set(WubiEngine *engine, const char *key, uint32_t value);

bool wubi_engine_learning_load(WubiEngine *engine, const char *path);
bool wubi_engine_learning_save(WubiEngine *engine, const char *path);
bool wubi_engine_configure_english(WubiEngine *engine, const char *personal_path);
bool wubi_engine_save_english_learning(WubiEngine *engine);
bool wubi_engine_set_association_store(WubiEngine *engine, const char *path);

uint32_t wubi_engine_type_letter(WubiEngine *engine, char ch);
uint32_t wubi_engine_handle_char(WubiEngine *engine, uint32_t code_point);
uint32_t wubi_engine_backspace(WubiEngine *engine);
uint32_t wubi_engine_space(WubiEngine *engine);
uint32_t wubi_engine_enter(WubiEngine *engine);
uint32_t wubi_engine_escape(WubiEngine *engine);
uint32_t wubi_engine_digit(WubiEngine *engine, uint32_t digit);
uint32_t wubi_engine_select_candidate(WubiEngine *engine, size_t offset);
uint32_t wubi_engine_move_selection(WubiEngine *engine, int32_t delta);
uint32_t wubi_engine_page(WubiEngine *engine, int32_t direction);
char *wubi_engine_commit(WubiEngine *engine);
uint32_t wubi_engine_composition_terminated(WubiEngine *engine);
uint32_t wubi_engine_shift_tap(WubiEngine *engine, bool right);

bool wubi_engine_has_association(WubiEngine *engine);
bool wubi_engine_close_association(WubiEngine *engine);
size_t wubi_engine_association_count(WubiEngine *engine);
char *wubi_engine_association_word(WubiEngine *engine, size_t index);
size_t wubi_engine_association_selected(WubiEngine *engine);
bool wubi_engine_association_move(WubiEngine *engine, int32_t delta);
bool wubi_engine_association_page(WubiEngine *engine, int32_t direction);
uint32_t wubi_engine_association_select(WubiEngine *engine, size_t offset);

bool wubi_engine_is_chinese(WubiEngine *engine);
uint32_t wubi_engine_set_chinese(WubiEngine *engine, bool chinese);
bool wubi_engine_is_full_shape(WubiEngine *engine);
bool wubi_engine_toggle_shape(WubiEngine *engine);
bool wubi_engine_is_full_width_punct(WubiEngine *engine);
bool wubi_engine_toggle_punct(WubiEngine *engine);

bool wubi_engine_is_composing(WubiEngine *engine);
bool wubi_engine_is_inline_ascii(WubiEngine *engine);
bool wubi_engine_has_multiple_pages(WubiEngine *engine);
size_t wubi_engine_page_index(WubiEngine *engine);
size_t wubi_engine_page_count(WubiEngine *engine);
bool wubi_engine_candidate_group_start(WubiEngine *engine, size_t index);

char *wubi_engine_take_commit(WubiEngine *engine);
char *wubi_engine_buffer(WubiEngine *engine);
char *wubi_engine_marked_text(WubiEngine *engine);

size_t wubi_engine_candidate_count(WubiEngine *engine);
char *wubi_engine_candidate_word(WubiEngine *engine, size_t index);
char *wubi_engine_candidate_hint(WubiEngine *engine, size_t index);
size_t wubi_engine_selected(WubiEngine *engine);

void wubi_string_free(char *text);

#ifdef __cplusplus
}
#endif

#endif
