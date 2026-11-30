# `windowed()` with `step > 1` loses the last, padded window

When the window advances by more than one item, the final window that should
be padded with `fillvalue` is missing:

```python
>>> from more_itertools import windowed
>>> list(windowed([1, 2, 3, 4, 5, 6], 3, fillvalue='!', step=2))
[(1, 2, 3), (3, 4, 5)]          # expected [(1, 2, 3), (3, 4, 5), (5, 6, '!')]
```

`step=1` behaves correctly.

**Where:** the bug is in `windowed` in `more_itertools/more.py`.
