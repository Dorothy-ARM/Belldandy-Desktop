#include <utf8.h>

#include <string_view>

#include "en.hpp"

namespace {
using language::DeinflectionResult;
using language::LanguageProcessor;
using language::MissingPosPolicy;
using language::TextVariant;
using language::TraceCandidate;
using language::TraceSource;


// Space-delimited alphabetic scripts aligned with Fushi word_scan.cpp so English
// phrase lookup never truncates mid-word (e.g. "took office" must not cut "took off").
bool is_space_delimited_letter(char32_t c) {
  if ((c >= 0x0041 && c <= 0x005A) || (c >= 0x0061 && c <= 0x007A)) return true;
  if (c == 0x00AA || c == 0x00B5 || c == 0x00BA) return true;
  if ((c >= 0x00C0 && c <= 0x00D6) || (c >= 0x00D8 && c <= 0x00F6) || (c >= 0x00F8 && c <= 0x02AF)) return true;
  if (c >= 0x1E00 && c <= 0x1EFF) return true;
  if (c >= 0x0370 && c <= 0x03FF) return true;
  if (c >= 0x1F00 && c <= 0x1FFF) return true;
  if (c >= 0x0400 && c <= 0x052F) return true;
  if ((c >= 0x0531 && c <= 0x0556) || (c >= 0x0561 && c <= 0x0587)) return true;
  if ((c >= 0x05D0 && c <= 0x05EA) || (c >= 0x05EF && c <= 0x05F2)) return true;
  if ((c >= 0x0620 && c <= 0x063F) || (c >= 0x0641 && c <= 0x064A) || c == 0x066E || c == 0x066F ||
      (c >= 0x0671 && c <= 0x06D3) || c == 0x06D5 || c == 0x06EE || c == 0x06EF || (c >= 0x06FA && c <= 0x06FC) ||
      c == 0x06FF || (c >= 0x0750 && c <= 0x077F) || (c >= 0x08A0 && c <= 0x08BD)) {
    return true;
  }
  if ((c >= 0x10A0 && c <= 0x10C5) || (c >= 0x10D0 && c <= 0x10FA)) return true;
  return false;
}

bool is_scan_whitespace(char32_t c) {
  return c == 0x20 || (c >= 0x09 && c <= 0x0D) || c == 0xA0 || c == 0x1680 || (c >= 0x2000 && c <= 0x200A) ||
         c == 0x2028 || c == 0x2029 || c == 0x202F || c == 0x205F || c == 0x3000;
}

bool is_word_apostrophe(char32_t c) {
  return c == '\'' || c == 0x2018 || c == 0x2019 || c == 0x02BC;
}

class EnglishLanguageProcessor final : public LanguageProcessor {
 public:
  std::string_view id() const override { return "en"; }

  std::vector<TextVariant> preprocess(const std::string& text) const override { return language::en::preprocess(text); }

  std::vector<TextVariant> preprocess_for_lookup(const std::string& text, char32_t next_char) const override {
    if (text.empty()) {
      return {};
    }
    auto end_it = text.end();
    const char32_t last_char = utf8::prior(end_it, text.begin());
    if (is_scan_whitespace(last_char)) {
      return {};
    }
    if (next_char != 0 &&
        ((is_space_delimited_letter(last_char) &&
          (is_space_delimited_letter(next_char) || is_word_apostrophe(next_char))) ||
         (is_word_apostrophe(last_char) && is_space_delimited_letter(next_char)))) {
      return {};
    }
    return preprocess(text);
  }

  std::vector<DeinflectionResult> deinflect(const std::string& text) const override {
    return language::en::deinflect(text);
  }

  std::vector<TextVariant> postprocess(const std::string& text) const override {
    return language::en::postprocess(text);
  }

  uint32_t pos_to_conditions(const std::vector<std::string>& part_of_speech) const override {
    return language::en::pos_to_conditions(part_of_speech);
  }

  MissingPosPolicy missing_pos_policy() const override { return MissingPosPolicy::Keep; }
};

}

namespace language::en {

bool is_closing_quote(char32_t next, char32_t following) {
  return is_word_apostrophe(next) && !is_space_delimited_letter(following) &&
         !(following >= U'0' && following <= U'9');
}

const LanguageProcessor& get() {
  static const EnglishLanguageProcessor processor;
  return processor;
}

}
