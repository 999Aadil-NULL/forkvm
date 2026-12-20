# `unique_everseen` with a `key` returning unhashable values keeps duplicates

When `key` returns an unhashable value (for example a list), elements whose
keys are equal are all yielded instead of only the first one:

```python
>>> from more_itertools import unique_everseen
>>> list(unique_everseen([[1, 2], [1, 3], [2, 4]], key=lambda x: [x[0]]))
[[1, 2], [1, 3], [2, 4]]      # expected [[1, 2], [2, 4]]
```

Hashable keys, and unhashable elements without a `key`, work correctly.

**Where:** the bug is in `unique_everseen` in `more_itertools/recipes.py`.
