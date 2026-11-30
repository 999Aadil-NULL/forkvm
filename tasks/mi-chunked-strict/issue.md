# `chunked(..., strict=True)` hands out the short final chunk before raising

The docs say that with `strict=True`, `ValueError` is raised *before* the last
list is yielded when the length is not divisible by `n`. Instead the short
chunk is yielded first, so a consumer processes partial data before it learns
the input was invalid:

```python
>>> from more_itertools import chunked
>>> seen = []
>>> try:
...     for c in chunked([1, 2, 3, 4, 5], 2, strict=True):
...         seen.append(c)
... except ValueError:
...     pass
>>> seen
[[1, 2], [3, 4], [5]]      # expected [[1, 2], [3, 4]]
```

**Where:** the bug is in `chunked` in `more_itertools/more.py`.
