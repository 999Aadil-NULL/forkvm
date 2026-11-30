# Negative UTC offsets with minutes are parsed wrongly

Offset date-times west of UTC that have a minutes part come back with the
wrong offset:

```python
>>> import tomli
>>> tomli.loads('t = 2021-01-01T00:00:00-03:30')['t'].utcoffset()
datetime.timedelta(days=-1, seconds=77400)   # = -02:30, expected -03:30
```

Positive offsets (`+05:30`) and whole-hour offsets (`-05:00`) are correct.

**Where:** the bug is in `cached_tz` in `src/tomli/_re.py`.
