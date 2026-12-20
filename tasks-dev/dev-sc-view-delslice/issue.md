# Deleting a slice through `SortedDict.keys()` corrupts the dict

Deleting a slice from a sorted dict's keys view removes the wrong items from
the underlying dict. Afterwards the dict and its sorted keys disagree: lookups
raise `KeyError` and `len()` is wrong. Deleting a single index works.

```python
>>> from sortedcontainers import SortedDict
>>> sd = SortedDict({'a': 1, 'b': 2, 'c': 3, 'd': 4})
>>> del sd.keys()[:2]
>>> dict(sd)
{'a': 1, 'b': 2}              # expected {'c': 3, 'd': 4}
```

**Where:** the bug is in the function that implements `del` on `SortedDict`
views (`SortedKeysView`, `SortedItemsView`, `SortedValuesView`) in
`sortedcontainers/sorteddict.py`.
