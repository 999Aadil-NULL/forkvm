# `LRUCache` evicts entries that were just read with `get()`

Reading an entry with `cache.get(key)` should make it the most recently used
one, just like `cache[key]` does. With `get()` the entry is still evicted
first when the cache is full, as if it had never been read. Code that reads
with `[]` behaves correctly.

**Where:** the bug is in the `LRUCache` class in `src/cachetools/__init__.py`.
