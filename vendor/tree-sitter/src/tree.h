#ifndef TREE_SITTER_TREE_H_
#define TREE_SITTER_TREE_H_

#include "./subtree.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
  const Subtree *child;
  const Subtree *parent;
  Length position;
  TSSymbol alias_symbol;
} ParentCacheEntry;

struct TSTree {
  Subtree root;
  const TSLanguage *language;
#ifdef __wasm__
  // The WebAssembly instance that owns the language's function pointers.
  uint32_t language_context_id;
  // Created lazily when another instance requests the tree's language.
  const TSLanguage *volatile unparseable_language;
#endif
  TSRange *included_ranges;
  unsigned included_range_count;
  // Unique among all trees of the process; the path cache of ts_node_parent belongs to one.
  uint32_t id;
};

TSTree *ts_tree_new(Subtree root, const TSLanguage *language, const TSRange *included_ranges, unsigned included_range_count);
TSNode ts_node_new(const TSTree *tree, const Subtree *subtree, Length position, TSSymbol alias);

#ifdef __cplusplus
}
#endif

#endif  // TREE_SITTER_TREE_H_
