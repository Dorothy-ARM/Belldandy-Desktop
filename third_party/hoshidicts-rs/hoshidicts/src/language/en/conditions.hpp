#pragma once

#include <cstdint>

namespace language::en {

enum ConditionBits : uint32_t {
  V_BASE_BIT = 1u << 0,
  V_INFL_BIT = 1u << 1,
  V_PHR_BASE_BIT = 1u << 2,
  V_PHR_INFL_BIT = 1u << 3,
  V_PHR_SELF_BIT = 1u << 4,
  V_SELF_BIT = 1u << 5,
  NP_BIT = 1u << 6,
  NS_BIT = 1u << 7,
  N_SELF_BIT = 1u << 8,
  ADJ_BASE_BIT = 1u << 9,
  ADJ_INFL_BIT = 1u << 10,
  ADJ_SELF_BIT = 1u << 11,
  ADV_BIT = 1u << 12,
};

enum Conditions : uint32_t {
  V_BASE = V_BASE_BIT,
  V_INFL = V_INFL_BIT,
  V_PHR_BASE = V_PHR_BASE_BIT,
  V_PHR_INFL = V_PHR_INFL_BIT,
  V_PHR = V_PHR_SELF_BIT | V_PHR_INFL | V_PHR_BASE | V_BASE,
  V = V_SELF_BIT | V_PHR | V_INFL | V_BASE,
  NP = NP_BIT,
  NS = NS_BIT,
  N = N_SELF_BIT | NP | NS,
  ADJ_BASE = ADJ_BASE_BIT,
  ADJ_INFL = ADJ_INFL_BIT,
  ADJ = ADJ_SELF_BIT | ADJ_INFL | ADJ_BASE,
  ADV = ADV_BIT,
};

}
