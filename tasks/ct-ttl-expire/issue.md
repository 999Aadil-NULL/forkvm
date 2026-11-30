# `TTLCache` still returns an item at the exact moment it expires

An item whose expiry time equals the current time should already be gone, but
`key in cache` is `True` and `cache[key]` returns the value. `cache.expire()`
at the same moment does remove it, so the cache disagrees with itself:

```python
>>> from cachetools import TTLCache
>>> now = [0]
>>> c = TTLCache(maxsize=10, ttl=5, timer=lambda: now[0])
>>> c['a'] = 1
>>> now[0] = 5
>>> 'a' in c, c.get('a')
(True, 1)          # expected (False, None)
```

**Where:** the bug is in `TTLCache.__contains__` and `TTLCache.__getitem__` in `src/cachetools/__init__.py`.
