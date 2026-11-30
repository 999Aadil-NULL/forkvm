# `merge_with` does not call `func` for keys that appear in only one dict

`func` should always receive the list of values for a key. For keys present in
just one of the dicts the raw value comes back instead:

```python
>>> from toolz import merge_with
>>> merge_with(tuple, {'a': 1, 'b': 2}, {'b': 3, 'c': 4})
{'a': 1, 'b': (2, 3), 'c': 4}          # expected {'a': (1,), 'b': (2, 3), 'c': (4,)}
>>> merge_with(len, {'x': [1, 2]})
{'x': [1, 2]}                          # expected {'x': 1}
```

Callers that rely on `func` seeing a list get the bare value whenever a key is
unique.

**Where:** the bug is in `merge_with` in `toolz/dicttoolz.py`.
