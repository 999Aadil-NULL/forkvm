# `TTLCache` still reports an item as present at the exact moment it expires

An item whose expiry time equals the current time should already be gone, but
`key in cache` is still `True`, although `cache[key]` raises `KeyError` and
`cache.get(key)` returns `None` at that moment, so the cache disagrees with itself:

```python
>>> from cachetools import TTLCache
>>> now = [0]
>>> c = TTLCache(maxsize=10, ttl=5, timer=lambda: now[0])
>>> c['a'] = 1
>>> now[0] = 5
>>> 'a' in c, c.get('a')
(True, None)       # expected (False, None)
```

**Where:** the bug is in `TTLCache.__contains__` in `src/cachetools/__init__.py`.
