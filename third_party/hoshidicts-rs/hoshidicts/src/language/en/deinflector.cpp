#include <algorithm>
#include <cctype>
#include <cstddef>
#include <cstdint>
#include <ranges>
#include <string>
#include <string_view>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include "conditions.hpp"
#include "en.hpp"
#include "irregular_data.hpp"

// English deinflection engine aligned with Fushi (GPLv3, https://github.com/hajisensai/Fushi)
// and Yomitan english-transforms rules, adapted to hoshidicts LanguageProcessor interfaces.

namespace {
using language::DeinflectionResult;
using language::LanguageProcessor;
using language::MissingPosPolicy;
using language::TextVariant;
using language::TraceCandidate;
using language::TraceSource;


using language::en::ADJ;
using language::en::ADJ_BASE;
using language::en::ADJ_INFL;
using language::en::ADV;
using language::en::N;
using language::en::NP;
using language::en::NS;
using language::en::V;
using language::en::V_BASE;
using language::en::V_INFL;
using language::en::V_PHR;
using language::en::V_PHR_BASE;
using language::en::V_PHR_INFL;

constexpr int kMaxRecursionDepth = 10;
constexpr size_t kMaxWorkItems = 512;
constexpr size_t kMaxResults = 512;
constexpr size_t kMaxTracesPerResult = 8;
constexpr size_t kMaxPlaceholderSlots = 2;
constexpr size_t kInterposedMaxWords = 4;

enum class StemExcludeKind : uint8_t {
  None,
  VerbBare,
  VerbSilentE,
  DegreeBare,
  DegreeSilentE,
  YAdjBare,
  YAdjSilentE,
};

struct SuffixRule {
  std::string from;
  std::string to;
  uint32_t conditions_in;
  uint32_t conditions_out;
  int group_id;
  bool is_whole_word = false;
  bool phrasal_verb = false;
  bool phrase_head = false;
  StemExcludeKind stem_exclude = StemExcludeKind::None;
};

struct PrefixRule {
  std::string from;
  std::string to;
  uint32_t conditions_in;
  uint32_t conditions_out;
  int group_id;
};

struct PlaceholderOption {
  std::string_view text;
  bool requires_following_word;
};

struct PlaceholderGroupSpec {
  std::vector<std::string_view> forms;
  std::vector<std::string_view> placeholders;
  bool requires_following_word;
};

bool is_ascii_vowel(char c) { return c == 'a' || c == 'e' || c == 'i' || c == 'o' || c == 'u'; }

bool is_onset_consonant(char c) {
  return c >= 'a' && c <= 'z' && !is_ascii_vowel(c) && c != 'y';
}

bool char_in_set(char c, std::string_view set) { return set.find(c) != std::string_view::npos; }

// Matches ^y?(?:qu|[bcdfghjklmnpqrstvwxz])*$ deterministically in O(n) with zero allocations.
bool matches_onset_prefix(std::string_view prefix) {
  size_t i = 0;
  if (i < prefix.size() && prefix[i] == 'y') {
    ++i;
  }
  while (i < prefix.size()) {
    if (i + 1 < prefix.size() && prefix[i] == 'q' && prefix[i + 1] == 'u') {
      i += 2;
    } else if (is_onset_consonant(prefix[i])) {
      ++i;
    } else {
      return false;
    }
  }
  return true;
}

bool stem_excluded_bare(std::string_view stem, std::string_view single_set, std::string_view double_set) {
  const size_t n = stem.size();
  if (n < 2) {
    return false;
  }
  if (char_in_set(stem[n - 1], single_set) && is_ascii_vowel(stem[n - 2])) {
    if (matches_onset_prefix(stem.substr(0, n - 2))) {
      return true;
    }
  }
  if (n >= 3 && stem[n - 1] == stem[n - 2] && char_in_set(stem[n - 1], double_set) && is_ascii_vowel(stem[n - 3])) {
    if (matches_onset_prefix(stem.substr(0, n - 3))) {
      return true;
    }
  }
  return false;
}

bool stem_excluded_silent_e(std::string_view stem, std::string_view single_set) {
  const size_t n = stem.size();
  if (n < 4 || stem[n - 1] != 'e') {
    return false;
  }
  if (stem[n - 2] == stem[n - 3] && char_in_set(stem[n - 2], single_set) && is_ascii_vowel(stem[n - 4])) {
    return matches_onset_prefix(stem.substr(0, n - 4));
  }
  return false;
}

std::string ascii_lower(std::string_view s) {
  std::string out(s);
  for (char& c : out) {
    if (c >= 'A' && c <= 'Z') {
      c = static_cast<char>(c - 'A' + 'a');
    }
  }
  return out;
}

bool stem_admitted(StemExcludeKind kind, std::string_view stem) {
  if (kind == StemExcludeKind::None) {
    return true;
  }
  const std::string lowered = ascii_lower(stem);
  switch (kind) {
    case StemExcludeKind::None:
      return true;
    case StemExcludeKind::VerbBare:
      return !stem_excluded_bare(lowered, "bdgklmnprstz", "bdgkmnprt");
    case StemExcludeKind::VerbSilentE:
      return !stem_excluded_silent_e(lowered, "bdgklmnprstz");
    case StemExcludeKind::DegreeBare:
      return !stem_excluded_bare(lowered, "bdgmnt", "bdgmnt");
    case StemExcludeKind::DegreeSilentE:
      return !stem_excluded_silent_e(lowered, "bdgmnt");
    case StemExcludeKind::YAdjBare:
      return !stem_excluded_bare(lowered, "glmnprst", "gmnprt");
    case StemExcludeKind::YAdjSilentE:
      return !stem_excluded_silent_e(lowered, "glmnprst");
  }
  return true;
}

bool conditions_match(uint32_t current_conditions, uint32_t rule_conditions_in) {
  return current_conditions == 0 || (current_conditions & rule_conditions_in) != 0;
}

bool starts_with(std::string_view text, std::string_view prefix) {
  return text.size() >= prefix.size() && text.substr(0, prefix.size()) == prefix;
}

bool interposed_object_token_ok(std::string_view token) {
  static constexpr std::string_view kBreaks[] = {
      ",", ";", ":", "!", "?", "\"", "(", ")", "[", "]", "\xe2\x80\x9c", "\xe2\x80\x9d", "\xe2\x80\x93",
      "\xe2\x80\x94", "\xe2\x80\xa6"};
  if (token.empty() || token.back() == '.') {
    return false;
  }
  for (std::string_view mark : kBreaks) {
    if (token.find(mark) != std::string_view::npos) {
      return false;
    }
  }
  for (unsigned char c : token) {
    if (std::isalnum(c) != 0 || c >= 0x80) {
      return true;
    }
  }
  return false;
}

bool traces_equal(const std::vector<TransformGroup>& a, const std::vector<TransformGroup>& b) {
  if (a.size() != b.size()) {
    return false;
  }
  for (size_t i = 0; i < a.size(); ++i) {
    if (a[i].name != b[i].name) {
      return false;
    }
  }
  return true;
}

void add_deinflection_result(std::vector<DeinflectionResult>& results, const std::string& text, uint32_t conditions,
                             const std::vector<TransformGroup>& trace) {
  TraceCandidate candidate{
      .deinflected = text, .preprocessor_steps = 0, .source = TraceSource::Algorithm, .trace = trace};

  auto it = std::ranges::find_if(results, [&](const DeinflectionResult& result) {
    return result.text == text && result.conditions == conditions;
  });
  if (it == results.end()) {
    if (results.size() >= kMaxResults) {
      return;
    }
    DeinflectionResult result{.text = text, .conditions = conditions};
    result.trace_candidates.push_back(std::move(candidate));
    results.push_back(std::move(result));
    return;
  }

  if (it->trace_candidates.size() >= kMaxTracesPerResult) {
    return;
  }
  const bool duplicate = std::ranges::any_of(it->trace_candidates, [&](const TraceCandidate& existing) {
    return traces_equal(existing.trace, candidate.trace);
  });
  if (!duplicate) {
    it->trace_candidates.push_back(std::move(candidate));
  }
}

class EnglishDeinflector final {
 public:
  EnglishDeinflector() {
    init_phrasal_tables();
    init_placeholders();
    init_transforms();
  }

  std::vector<DeinflectionResult> deinflect(const std::string& text) const {
    struct WorkItem {
      std::string text;
      uint32_t conditions = 0;
      std::vector<TransformGroup> trace;
      int depth = 0;
      uint8_t placeholder_count = 0;
    };

    std::vector<DeinflectionResult> results;
    if (text.empty()) {
      add_deinflection_result(results, text, 0, {});
      return results;
    }

    std::vector<WorkItem> queue;
    queue.reserve(32);
    queue.push_back({.text = text, .conditions = 0, .trace = {}, .depth = 0, .placeholder_count = 0});

    std::unordered_set<std::string> visited_states;
    visited_states.reserve(64);

    auto make_state_key = [](const std::string& t, uint32_t cond, uint8_t placeholder_count) {
      std::string key;
      key.reserve(t.size() + 16);
      key.append(t);
      key.push_back('\x1f');
      key.append(std::to_string(cond));
      key.push_back(static_cast<char>('0' + placeholder_count));
      return key;
    };
    visited_states.insert(make_state_key(text, 0, false));

    auto enqueue = [&](std::string next_text, uint32_t next_conditions, const std::vector<TransformGroup>& base_trace,
                       int group_id, int next_depth, uint8_t next_placeholder_count) {
      if (next_text.empty() || next_depth > kMaxRecursionDepth) {
        return;
      }
      auto next_trace = base_trace;
      next_trace.push_back(groups_[static_cast<size_t>(group_id)]);
      add_deinflection_result(results, next_text, next_conditions, next_trace);

      if (queue.size() >= kMaxWorkItems) {
        return;
      }
      auto key = make_state_key(next_text, next_conditions, next_placeholder_count);
      if (visited_states.insert(std::move(key)).second) {
        queue.push_back({.text = std::move(next_text),
                         .conditions = next_conditions,
                         .trace = std::move(next_trace),
                         .depth = next_depth,
                         .placeholder_count = next_placeholder_count});
      }
    };

    add_deinflection_result(results, text, 0, {});

    for (size_t qi = 0; qi < queue.size(); ++qi) {
      // Copy lightweight metadata and text before potential queue reallocation.
      const std::string current_text = queue[qi].text;
      const uint32_t current_conditions = queue[qi].conditions;
      const std::vector<TransformGroup> current_trace = queue[qi].trace;
      const int current_depth = queue[qi].depth;
      const uint8_t current_placeholder_count = queue[qi].placeholder_count;

      if (current_text.size() <= 1 || current_depth >= kMaxRecursionDepth) {
        continue;
      }

      const int next_depth = current_depth + 1;

      // 1. Suffix and wholeWord rules on full text (longest suffix first).
      const std::string_view last_word = [&]() -> std::string_view {
        const std::string_view sv(current_text);
        const size_t sp = sv.rfind(' ');
        return sp == std::string_view::npos ? sv : sv.substr(sp + 1);
      }();

      // A pair of dictionary placeholders already fixes the phrase structure. Still inflect the
      // head (3a), but do not cross-product those head variants with speculative tail stems.
      const size_t max_len = current_placeholder_count == 2 ? 0 : std::min(max_suffix_bytes_, current_text.size());
      for (size_t len = max_len; len > 0; --len) {
        const size_t split = current_text.size() - len;
        const std::string suffix = current_text.substr(split);
        const auto it = suffix_rules_.find(suffix);
        if (it == suffix_rules_.end()) {
          continue;
        }
        const std::string_view prefix(current_text.data(), split);
        for (const auto& rule : it->second) {
          if (rule.is_whole_word && !prefix.empty()) {
            continue;
          }
          if (!conditions_match(current_conditions, rule.conditions_in)) {
            continue;
          }
          if (blocked_by_irregular(last_word, rule)) {
            continue;
          }
          std::string transformed;
          transformed.reserve(prefix.size() + rule.to.size());
          transformed.append(prefix);
          transformed.append(rule.to);
          if (transformed == current_text || !stem_admitted(rule.stem_exclude, transformed)) {
            continue;
          }
          enqueue(std::move(transformed), rule.conditions_out, current_trace, rule.group_id, next_depth,
                  current_placeholder_count);
        }
      }

      // 2. Prefix rules.
      for (const auto& rule : prefix_rules_) {
        if (current_text.size() <= rule.from.size() || !starts_with(current_text, rule.from)) {
          continue;
        }
        if (!conditions_match(current_conditions, rule.conditions_in)) {
          continue;
        }
        std::string transformed;
        transformed.reserve(rule.to.size() + current_text.size() - rule.from.size());
        transformed.append(rule.to);
        transformed.append(current_text, rule.from.size(), std::string::npos);
        if (transformed == current_text) {
          continue;
        }
        const uint32_t next_conditions =
            current_conditions == 0 ? rule.conditions_out : (rule.conditions_out & current_conditions);
        if (current_conditions != 0 && next_conditions == 0) {
          continue;
        }
        enqueue(std::move(transformed), next_conditions, current_trace, rule.group_id, next_depth,
                current_placeholder_count);
      }

      // 3. Multi-word rules: head-word inflection (verb head + noun head), interposed object, placeholders.
      const size_t first_sp = current_text.find(' ');
      if (first_sp == std::string::npos || first_sp == 0 || first_sp + 1 >= current_text.size()) {
        continue;
      }
      const std::string_view head(current_text.data(), first_sp);
      const std::string_view tail(current_text.data() + first_sp + 1, current_text.size() - first_sp - 1);
      const size_t next_sp = tail.find(' ');
      const std::string_view next_word = next_sp == std::string_view::npos ? tail : tail.substr(0, next_sp);
      if (next_word.empty()) {
        continue;
      }

      // 3a. Head-word verb/noun inflection (phrasal verbs, multi-word verb phrases, plural noun heads).
      const size_t head_max_len = std::min(max_suffix_bytes_, head.size());
      for (size_t len = head_max_len; len > 0; --len) {
        const size_t split = head.size() - len;
        const std::string suffix(head.substr(split));
        const auto it = suffix_rules_.find(suffix);
        if (it == suffix_rules_.end()) {
          continue;
        }
        const std::string_view head_prefix = head.substr(0, split);
        for (const auto& rule : it->second) {
          if (!rule.phrasal_verb && !rule.phrase_head) {
            continue;
          }
          if (rule.is_whole_word && !head_prefix.empty()) {
            continue;
          }
          const bool head_untouched = (current_conditions & V_PHR_BASE) == 0;
          const bool tail_reduced_alike = (current_conditions & rule.conditions_out) != 0;
          if (!conditions_match(current_conditions, rule.conditions_in) &&
              !(rule.phrasal_verb && head_untouched && tail_reduced_alike)) {
            continue;
          }
          if (blocked_by_irregular(head, rule)) {
            continue;
          }
          std::string transformed_head;
          transformed_head.reserve(head_prefix.size() + rule.to.size());
          transformed_head.append(head_prefix);
          transformed_head.append(rule.to);
          if (transformed_head.empty() || transformed_head == head ||
              !stem_admitted(rule.stem_exclude, transformed_head)) {
            continue;
          }
          std::string transformed;
          transformed.reserve(transformed_head.size() + 1 + tail.size());
          transformed.append(transformed_head);
          transformed.push_back(' ');
          transformed.append(tail);
          const uint32_t out_cond = rule.phrasal_verb ? V_PHR_BASE : rule.conditions_out;
          enqueue(std::move(transformed), out_cond, current_trace, rule.group_id, next_depth,
                  current_placeholder_count);
        }
      }

      // 3b. Interposed object removal ("picked it up" -> "picked up" -> "pick up").
      const bool next_is_phrasal_word = phrasal_words_.contains(std::string(next_word));
      if (conditions_match(current_conditions, 0) && !next_is_phrasal_word &&
          !interposed_head_exclude_.contains(ascii_lower(head))) {
        size_t pos = 0;
        size_t particle_start = std::string::npos;
        size_t object_words = 0;
        while (pos < tail.size()) {
          size_t end = tail.find(' ', pos);
          if (end == std::string::npos) {
            end = tail.size();
          }
          const std::string token(tail.substr(pos, end - pos));
          if (phrasal_words_.contains(token)) {
            if (phrasal_particles_.contains(token)) {
              particle_start = pos;
            }
            break;
          }
          // Initial "that" can be a determiner ("pick that book up"); later it starts a clause.
          const auto lower = ascii_lower(token);
          if (!interposed_object_token_ok(token) || interposed_object_exclude_.contains(lower) ||
              (object_words != 0 && lower == "that") ||
              ++object_words > kInterposedMaxWords) {
            break;
          }
          if (end == tail.size()) {
            break;
          }
          pos = end + 1;
        }
        if (particle_start != std::string::npos && particle_start > 0) {
          std::string transformed;
          transformed.reserve(head.size() + 1 + (tail.size() - particle_start));
          transformed.append(head);
          transformed.push_back(' ');
          transformed.append(tail.substr(particle_start));
          enqueue(std::move(transformed), V_PHR_INFL, current_trace, interposed_group_id_, next_depth,
                  current_placeholder_count);
        }
      }

      // 3c. Idiom pronoun-to-placeholder replacement ("cover his tracks" -> "cover one's tracks").
      if (current_placeholder_count == 0 && conditions_match(current_conditions, 0)) {
        std::vector<std::string_view> tokens;
        for (size_t pos = 0; pos <= current_text.size();) {
          size_t end = current_text.find(' ', pos);
          if (end == std::string::npos) {
            end = current_text.size();
          }
          tokens.push_back(std::string_view(current_text.data() + pos, end - pos));
          if (end == current_text.size()) {
            break;
          }
          pos = end + 1;
        }
        if (tokens.size() >= 2) {
          std::vector<size_t> slots;
          for (size_t i = 1; i < tokens.size() && slots.size() < kMaxPlaceholderSlots; ++i) {
            if (placeholder_forms_.contains(std::string(tokens[i]))) {
              slots.push_back(i);
            }
          }
          if (!slots.empty()) {
            std::vector<std::vector<std::string_view>> choices;
            choices.reserve(slots.size());
            bool any_choice = false;
            for (size_t slot : slots) {
              const bool is_last = slot + 1 == tokens.size();
              auto& list = choices.emplace_back();
              for (const auto& option : placeholder_forms_.at(std::string(tokens[slot]))) {
                if (is_last && option.requires_following_word) {
                  continue;
                }
                if (option.text == tokens[slot]) {
                  continue;
                }
                list.push_back(option.text);
              }
              if (!list.empty()) {
                any_choice = true;
              }
            }
            if (any_choice) {
              std::vector<size_t> pick(slots.size(), 0);
              while (true) {
                size_t k = 0;
                while (k < pick.size() && ++pick[k] > choices[k].size()) {
                  pick[k++] = 0;
                }
                if (k == pick.size()) {
                  break;
                }
                const bool both = pick.size() == 2 && pick[0] && pick[1];
                if (both && !compatible_placeholders(choices[0][pick[0] - 1], choices[1][pick[1] - 1])) {
                  continue;
                }
                std::vector<std::string_view> out_tokens = tokens;
                for (size_t j = 0; j < slots.size(); ++j) {
                  if (pick[j] != 0) {
                    out_tokens[slots[j]] = choices[j][pick[j] - 1];
                  }
                }
                std::string transformed;
                transformed.reserve(current_text.size() + 24);
                transformed.append(out_tokens[0]);
                for (size_t j = 1; j < out_tokens.size(); ++j) {
                  transformed.push_back(' ');
                  transformed.append(out_tokens[j]);
                }
                enqueue(std::move(transformed), current_conditions, current_trace, placeholder_group_id_, next_depth,
                        both ? 2 : 1);
                if (queue.size() >= kMaxWorkItems) {
                  break;
                }
              }
            }
          }
        }
      }
    }

    return results;
  }

 private:
  int add_group(std::string name, std::string description) {
    const int id = static_cast<int>(groups_.size());
    groups_.push_back({.name = std::move(name), .description = std::move(description)});
    return id;
  }

  void add_suffix_rule(std::string_view from, std::string_view to, uint32_t conditions_in, uint32_t conditions_out,
                       int group_id, bool phrasal_verb = false, bool phrase_head = false,
                       StemExcludeKind stem_exclude = StemExcludeKind::None) {
    max_suffix_bytes_ = std::max(max_suffix_bytes_, from.size());
    std::string key(from);
    suffix_rules_[key].push_back({.from = key,
                                  .to = std::string(to),
                                  .conditions_in = conditions_in,
                                  .conditions_out = conditions_out,
                                  .group_id = group_id,
                                  .is_whole_word = false,
                                  .phrasal_verb = phrasal_verb,
                                  .phrase_head = phrase_head,
                                  .stem_exclude = stem_exclude});
  }

  void add_whole_word_rule(std::string_view from, std::string_view to, uint32_t conditions_in, uint32_t conditions_out,
                           int group_id, bool phrasal_verb = false, bool phrase_head = false,
                           bool blocks_regular = false) {
    std::string key(from);
    if (blocks_regular) {
      irregular_block_masks_[key] |= conditions_in;
    }
    max_suffix_bytes_ = std::max(max_suffix_bytes_, key.size());
    suffix_rules_[key].push_back({.from = key,
                                  .to = std::string(to),
                                  .conditions_in = conditions_in,
                                  .conditions_out = conditions_out,
                                  .group_id = group_id,
                                  .is_whole_word = true,
                                  .phrasal_verb = phrasal_verb,
                                  .phrase_head = phrase_head,
                                  .stem_exclude = StemExcludeKind::None});
  }

  void add_prefix_rule(std::string from, std::string to, uint32_t conditions_in, uint32_t conditions_out,
                       int group_id) {
    prefix_rules_.push_back({.from = std::move(from),
                             .to = std::move(to),
                             .conditions_in = conditions_in,
                             .conditions_out = conditions_out,
                             .group_id = group_id});
  }

  void add_doubled_consonant_rules(std::string_view consonants, std::string_view suffix, uint32_t conditions_in,
                                   uint32_t conditions_out, int group_id, bool phrasal_verb = false) {
    for (char c : consonants) {
      add_suffix_rule(std::string{c, c} + std::string(suffix), std::string{c}, conditions_in, conditions_out, group_id,
                      phrasal_verb);
    }
  }

  bool blocked_by_irregular(std::string_view word, const SuffixRule& rule) const {
    if (rule.is_whole_word || irregular_block_masks_.empty()) {
      return false;
    }
    const auto it = irregular_block_masks_.find(ascii_lower(word));
    return it != irregular_block_masks_.end() && (it->second & rule.conditions_in) != 0;
  }

  void init_phrasal_tables() {
    static constexpr std::string_view kParticles[] = {
        "aboard",   "about",     "above",     "across",  "ahead",    "alongside",  "apart",    "around",  "aside",
        "astray",   "away",      "back",      "before",  "behind",   "below",      "beneath",  "besides", "between",
        "beyond",   "by",        "close",     "down",    "east",     "west",       "north",    "south",   "eastward",
        "westward", "northward", "southward", "forward", "backward", "backwards",  "forwards", "home",    "in",
        "inside",   "instead",   "near",      "off",     "on",       "opposite",   "out",      "outside", "over",
        "overhead", "past",      "round",     "since",   "through",  "throughout", "together", "under",   "underneath",
        "up",       "within",    "without"};
    static constexpr std::string_view kPrepositions[] = {
        "aback",  "about",    "above",  "across",  "after", "against", "ahead",   "along",  "among", "apart",
        "around", "as",       "aside",  "at",      "away",  "back",    "before",  "behind", "below", "between",
        "beyond", "by",       "down",   "even",    "for",   "forth",   "forward", "from",   "in",    "into",
        "of",     "off",      "on",     "onto",    "open",  "out",     "over",    "past",   "round", "through",
        "to",     "together", "toward", "towards", "under", "up",      "upon",    "way",    "with",  "without"};
    static constexpr std::string_view kHeadExclude[] = {
        "am",    "is",    "are",     "was",   "were",  "be",      "been",  "being", "has",   "have",  "had",   "having",
        "will",  "would", "shall",   "should","can",   "could",   "may",   "might", "must",  "ought", "the",   "a",
        "an",    "this",  "that",    "these", "those", "my",      "your",  "his",   "her",   "its",   "our",   "their",
        "i",     "you",   "he",      "she",   "it",    "we",      "they",  "me",    "him",   "us",    "them",  "and",
        "or",    "but",   "nor",     "so",    "yet",   "if",      "when",  "while", "because","although","though","than",
        "as",    "which", "who",     "whom",  "whose", "where",   "what",  "there", "here",  "not",   "very",  "too",
        "also",  "just",  "only",    "even"};
    static constexpr std::string_view kObjectExclude[] = {
        "am",   "is",     "are",   "was",   "were",    "be",      "been",   "being", "has",   "have",  "had",
        "will", "would",  "shall", "should","can",     "could",   "may",    "might", "must",  "and",   "or",
        "but",  "nor",    "yet",   "if",    "when",    "while",   "because","although","though","than","which",
        "who",  "whom",   "whose", "where", "i",       "he",      "she",    "we",    "they",  "not",
        "what", "how",    "why",   "since", "until",   "till",    "unless", "whether"};

    for (std::string_view w : kParticles) {
      phrasal_particles_.emplace(w);
      phrasal_words_.emplace(w);
    }
    for (std::string_view w : kPrepositions) {
      phrasal_words_.emplace(w);
    }
    for (std::string_view w : kHeadExclude) {
      interposed_head_exclude_.emplace(w);
    }
    for (std::string_view w : kObjectExclude) {
      interposed_object_exclude_.emplace(w);
    }
  }

  // A dictionary normally uses one placeholder convention throughout a phrase.
  // Preserve single substitutions and avoid multiplying incompatible spellings across slots.
  static bool compatible_placeholders(std::string_view a, std::string_view b) {
    auto abbreviated = [](std::string_view s) { return s == "sb" || s == "sth" || s == "sb's" || s == "sth's"; };
    if (abbreviated(a) != abbreviated(b)) return false;
    if (a.ends_with("'s") || a == "your") {
      if (b.ends_with("'s") || b == "your") return a == b;
    }
    return !(a.starts_with("someone") && b.starts_with("somebody")) &&
           !(a.starts_with("somebody") && b.starts_with("someone"));
  }


  void init_placeholders() {
    const std::vector<PlaceholderGroupSpec> specs = {
        {.forms = {"my", "your", "his", "her", "its", "our", "their"},
         .placeholders = {"your", "one's", "somebody's", "someone's", "sb's"},
         .requires_following_word = true},
        {.forms = {"its", "their"}, .placeholders = {"sth's"}, .requires_following_word = true},
        {.forms = {"me", "you", "him", "her", "us", "them"},
         .placeholders = {"somebody", "someone", "sb"},
         .requires_following_word = false},
        {.forms = {"it", "them"}, .placeholders = {"something", "sth"}, .requires_following_word = false},
        {.forms = {"myself", "yourself", "himself", "herself", "itself", "ourselves", "yourselves", "themselves"},
         .placeholders = {"yourself", "oneself"},
         .requires_following_word = false},
    };
    for (const auto& group : specs) {
      for (std::string_view form : group.forms) {
        auto& list = placeholder_forms_[std::string(form)];
        for (std::string_view ph : group.placeholders) {
          const bool seen = std::ranges::any_of(list, [&](const PlaceholderOption& opt) { return opt.text == ph; });
          if (!seen) {
            list.push_back({.text = ph, .requires_following_word = group.requires_following_word});
          }
        }
      }
    }
  }

  void init_transforms() {
    // plural (also applies to head noun of multi-word phrases: "birds of prey" -> "bird of prey")
    int id = add_group("plural", "Plural form of a noun");
    add_suffix_rule("s", "", NP, NS, id, false, true);
    add_suffix_rule("es", "", NP, NS, id, false, true);
    add_suffix_rule("ies", "y", NP, NS, id, false, true);
    add_suffix_rule("ves", "fe", NP, NS, id, false, true);
    add_suffix_rule("ves", "f", NP, NS, id, false, true);

    // possessive
    id = add_group("possessive", "Possessive form of a noun");
    add_suffix_rule("'s", "", N, N, id);
    add_suffix_rule("s'", "s", N, N, id);

    // past
    constexpr uint32_t kVerbInflIn = V_INFL | V_PHR_INFL;
    id = add_group("past", "Simple past tense of a verb");
    add_suffix_rule("ed", "", kVerbInflIn, V_BASE, id, true, false, StemExcludeKind::VerbBare);
    add_suffix_rule("ed", "e", kVerbInflIn, V_BASE, id, true, false, StemExcludeKind::VerbSilentE);
    add_suffix_rule("ied", "y", kVerbInflIn, V_BASE, id, true);
    add_suffix_rule("cked", "c", kVerbInflIn, V_BASE, id, true);
    add_doubled_consonant_rules("bdgklmnprstz", "ed", kVerbInflIn, V_BASE, id, true);
    add_suffix_rule("laid", "lay", kVerbInflIn, V_BASE, id, true);
    add_suffix_rule("paid", "pay", kVerbInflIn, V_BASE, id, true);
    add_suffix_rule("said", "say", kVerbInflIn, V_BASE, id, true);
    for (const auto& rule : language::en::data::kPastDoubledExceptions) {
      add_whole_word_rule(std::string(rule.from), std::string(rule.to), rule.conditions_in, rule.conditions_out, id,
                          true);
    }

    // ing
    id = add_group("ing", "Present participle of a verb");
    add_suffix_rule("ing", "", kVerbInflIn, V_BASE, id, true, false, StemExcludeKind::VerbBare);
    add_suffix_rule("ing", "e", kVerbInflIn, V_BASE, id, true, false, StemExcludeKind::VerbSilentE);
    add_suffix_rule("ying", "ie", kVerbInflIn, V_BASE, id, true);
    add_suffix_rule("cking", "c", kVerbInflIn, V_BASE, id, true);
    add_doubled_consonant_rules("bdgklmnprstz", "ing", kVerbInflIn, V_BASE, id, true);
    for (const auto& rule : language::en::data::kIngDoubledExceptions) {
      add_whole_word_rule(std::string(rule.from), std::string(rule.to), rule.conditions_in, rule.conditions_out, id,
                          true);
    }

    // 3rd pers. sing. pres
    id = add_group("3rd pers. sing. pres", "Third person singular present tense of a verb");
    add_suffix_rule("s", "", kVerbInflIn, V_BASE, id, true);
    add_suffix_rule("es", "", kVerbInflIn, V_BASE, id, true);
    add_suffix_rule("ies", "y", kVerbInflIn, V_BASE, id, true);

    // interposed object & pronoun placeholder group IDs
    interposed_group_id_ = add_group("interposed object", "Phrasal verb with interposed object");
    placeholder_group_id_ = add_group("pronoun placeholder", "Pronoun standing in for a placeholder in a set phrase");

    // archaic
    id = add_group("archaic", "Archaic form of a word");
    add_suffix_rule("'d", "ed", V, V, id);

    // adverb
    id = add_group("adverb", "Adverb form of an adjective");
    add_suffix_rule("ly", "", ADV, ADJ_BASE, id);
    add_suffix_rule("ily", "y", ADV, ADJ_BASE, id);
    add_suffix_rule("ly", "le", ADV, ADJ_BASE, id);

    // comparative
    id = add_group("comparative", "Comparative form of an adjective");
    add_suffix_rule("er", "", ADJ_INFL, ADJ_BASE, id, false, false, StemExcludeKind::DegreeBare);
    add_suffix_rule("er", "e", ADJ_INFL, ADJ_BASE, id, false, false, StemExcludeKind::DegreeSilentE);
    add_suffix_rule("ier", "y", ADJ_INFL, ADJ_BASE, id);
    add_doubled_consonant_rules("bdgmnt", "er", ADJ_INFL, ADJ_BASE, id);
    for (const auto& rule : language::en::data::kComparativeDoubledExceptions) {
      add_whole_word_rule(std::string(rule.from), std::string(rule.to), rule.conditions_in, rule.conditions_out, id);
    }

    // superlative
    id = add_group("superlative", "Superlative form of an adjective");
    add_suffix_rule("est", "", ADJ_INFL, ADJ_BASE, id, false, false, StemExcludeKind::DegreeBare);
    add_suffix_rule("est", "e", ADJ_INFL, ADJ_BASE, id, false, false, StemExcludeKind::DegreeSilentE);
    add_suffix_rule("iest", "y", ADJ_INFL, ADJ_BASE, id);
    add_doubled_consonant_rules("bdgmnt", "est", ADJ_INFL, ADJ_BASE, id);
    for (const auto& rule : language::en::data::kSuperlativeDoubledExceptions) {
      add_whole_word_rule(std::string(rule.from), std::string(rule.to), rule.conditions_in, rule.conditions_out, id);
    }

    // dropped g
    id = add_group("dropped g", "Dropped g in -ing form of a verb");
    add_suffix_rule("in'", "ing", V, V, id);

    // -y
    id = add_group("-y", "Adjective formed from a verb or noun");
    add_suffix_rule("y", "", ADJ, N | V, id, false, false, StemExcludeKind::YAdjBare);
    add_suffix_rule("y", "e", ADJ, N | V, id, false, false, StemExcludeKind::YAdjSilentE);
    add_doubled_consonant_rules("glmnprst", "y", ADJ, N | V, id);

    // prefixes
    id = add_group("un-", "Negative form of an adjective, adverb, or verb");
    add_prefix_rule("un", "", ADJ | ADV | V, ADJ | ADV | V, id);

    id = add_group("going-to future", "Going-to future tense of a verb");
    add_prefix_rule("going to ", "", V, V, id);

    id = add_group("will future", "Will-future tense of a verb");
    add_prefix_rule("will ", "", V, V, id);

    id = add_group("imperative negative", "Negative imperative form of a verb");
    add_prefix_rule("don't ", "", V, V, id);
    add_prefix_rule("do not ", "", V, V, id);

    // -able
    id = add_group("-able", "Adjective formed from a verb");
    add_suffix_rule("able", "", ADJ, V_BASE, id, false, false, StemExcludeKind::VerbBare);
    add_suffix_rule("able", "e", ADJ, V_BASE, id, false, false, StemExcludeKind::VerbSilentE);
    add_suffix_rule("iable", "y", ADJ, V_BASE, id);
    add_doubled_consonant_rules("bdgklmnprstz", "able", ADJ, V_BASE, id);

    // Irregular groups from Fushi en_irregular.json
    for (const auto& group : language::en::data::kIrregularGroups) {
      id = add_group(std::string(group.name), std::string(group.description));
      for (size_t i = 0; i < group.rule_count; ++i) {
        const auto& rule = group.rules[i];
        if (rule.is_whole_word) {
          add_whole_word_rule(std::string(rule.from), std::string(rule.to), rule.conditions_in, rule.conditions_out, id,
                              group.phrasal_verb, group.phrase_head, group.blocks_regular);
        } else {
          add_suffix_rule(std::string(rule.from), std::string(rule.to), rule.conditions_in, rule.conditions_out, id,
                          group.phrasal_verb, group.phrase_head);
        }
      }
    }
  }

  std::vector<TransformGroup> groups_;
  std::unordered_map<std::string, std::vector<SuffixRule>> suffix_rules_;
  std::vector<PrefixRule> prefix_rules_;
  std::unordered_map<std::string, uint32_t> irregular_block_masks_;
  std::unordered_set<std::string> phrasal_particles_;
  std::unordered_set<std::string> phrasal_words_;
  std::unordered_set<std::string> interposed_head_exclude_;
  std::unordered_set<std::string> interposed_object_exclude_;
  std::unordered_map<std::string, std::vector<PlaceholderOption>> placeholder_forms_;
  size_t max_suffix_bytes_ = 0;
  int interposed_group_id_ = -1;
  int placeholder_group_id_ = -1;
};

}  // namespace

namespace language::en {

std::vector<DeinflectionResult> deinflect(const std::string& text) {
  static const EnglishDeinflector deinflector;
  return deinflector.deinflect(text);
}

}  // namespace language::en
