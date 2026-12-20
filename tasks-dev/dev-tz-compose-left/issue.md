# `compose_left` applies the functions right to left

`compose_left(f, g)` should call `f` first and then `g`, the reverse of
`compose`. It currently behaves exactly like `compose`:

```python
>>> from toolz import compose_left
>>> inc = lambda i: i + 1
>>> double = lambda i: i * 2
>>> compose_left(inc, double)(3)
7          # expected 8: double(inc(3))
```

`compose` itself is correct.

**Where:** the bug is in `compose_left` in `toolz/functoolz.py`.
