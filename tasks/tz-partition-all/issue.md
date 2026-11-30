# `partition_all` drops an element from the last partition for lists

For sequences with a length, the final short partition loses its last element.
Generators are fine:

```python
>>> from toolz import partition_all
>>> list(partition_all(2, [1, 2, 3, 4, 5]))
[(1, 2), (3, 4), ()]          # expected [(1, 2), (3, 4), (5,)]
>>> list(partition_all(2, iter([1, 2, 3, 4, 5])))
[(1, 2), (3, 4), (5,)]
```

**Where:** the bug is in `partition_all` in `toolz/itertoolz.py`.
