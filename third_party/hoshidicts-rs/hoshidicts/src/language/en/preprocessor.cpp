#include <utf8proc.h>

#include <string>
#include <string_view>
#include <vector>

#include "../text_variants.hpp"
#include "en.hpp"

namespace {

void append_codepoint(std::string& text, utf8proc_int32_t codepoint) {
  utf8proc_uint8_t encoded[4];
  const auto size = utf8proc_encode_char(codepoint, encoded);
  text.append(reinterpret_cast<const char*>(encoded), static_cast<size_t>(size));
}

std::string unicode_lower(std::string_view text) {
  std::string result;
  result.reserve(text.size());

  size_t offset = 0;
  while (offset < text.size()) {
    utf8proc_int32_t codepoint = 0;
    const auto size = utf8proc_iterate(reinterpret_cast<const utf8proc_uint8_t*>(text.data() + offset),
                                       static_cast<utf8proc_ssize_t>(text.size() - offset), &codepoint);
    if (size < 0) {
      result.append(text.substr(offset));
      break;
    }

    append_codepoint(result, utf8proc_tolower(codepoint));
    offset += static_cast<size_t>(size);
  }
  return result;
}

std::string capitalize_first(std::string_view text) {
  if (text.empty()) {
    return std::string(text);
  }

  utf8proc_int32_t codepoint = 0;
  const auto size = utf8proc_iterate(reinterpret_cast<const utf8proc_uint8_t*>(text.data()),
                                     static_cast<utf8proc_ssize_t>(text.size()), &codepoint);
  if (size < 0) {
    return std::string(text);
  }

  std::string result;
  result.reserve(text.size());
  append_codepoint(result, utf8proc_toupper(codepoint));
  result.append(text.substr(static_cast<size_t>(size)));
  return result;
}

bool is_space_codepoint(utf8proc_int32_t codepoint) {
  return codepoint == ' ' || (codepoint >= 0x09 && codepoint <= 0x0D) || codepoint == 0x00A0 || codepoint == 0x1680 ||
         (codepoint >= 0x2000 && codepoint <= 0x200A) || codepoint == 0x2028 || codepoint == 0x2029 ||
         codepoint == 0x202F || codepoint == 0x205F || codepoint == 0x3000;
}

std::vector<std::string> normalize_typography(const std::string& text) {
  std::string normalized;
  normalized.reserve(text.size());
  bool changed = false;
  bool prev_space = false;

  size_t offset = 0;
  while (offset < text.size()) {
    utf8proc_int32_t codepoint = 0;
    const auto size = utf8proc_iterate(reinterpret_cast<const utf8proc_uint8_t*>(text.data() + offset),
                                       static_cast<utf8proc_ssize_t>(text.size() - offset), &codepoint);
    if (size < 0) {
      normalized.append(text.data() + offset, text.size() - offset);
      break;
    }

    if (codepoint == 0x2018 || codepoint == 0x2019 || codepoint == 0x02BC) {
      normalized.push_back('\'');
      changed = true;
      prev_space = false;
    } else if (is_space_codepoint(codepoint)) {
      if (prev_space) {
        changed = true;
      } else {
        normalized.push_back(' ');
        if (codepoint != ' ') {
          changed = true;
        }
        prev_space = true;
      }
    } else {
      normalized.append(text.data() + offset, static_cast<size_t>(size));
      prev_space = false;
    }
    offset += static_cast<size_t>(size);
  }

  if (!changed) {
    return {text};
  }
  return {text, std::move(normalized)};
}

const std::vector<language::internal::TextProcessorDefinition>& preprocessors() {
  static const std::vector<language::internal::TextProcessorDefinition> definitions = {
      {.process = normalize_typography},
      {.process = [](const std::string& str) { return std::vector<std::string>{str, unicode_lower(str)}; }},
      {.process = [](const std::string& str) { return std::vector<std::string>{str, capitalize_first(str)}; }},
  };
  return definitions;
}

}

namespace language::en {

std::vector<TextVariant> preprocess(const std::string& text) {
  return language::internal::process_text_variants(text, preprocessors());
}

std::vector<TextVariant> postprocess(const std::string& text) {
  if (text.find('\'') == std::string::npos) {
    return {{.text = text, .steps = 0}};
  }
  std::string typographic;
  typographic.reserve(text.size() + 4);
  for (char c : text) {
    if (c == '\'') {
      typographic.append("\xe2\x80\x99");
    } else {
      typographic.push_back(c);
    }
  }
  return {{.text = text, .steps = 0}, {.text = std::move(typographic), .steps = 1}};
}

}
