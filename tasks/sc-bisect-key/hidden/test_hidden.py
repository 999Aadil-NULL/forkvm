import bisect
import random

from sortedcontainers import SortedKeyList


def check(skl, key):
    keys = [skl._key(v) for v in skl]
    for k in sorted(set(keys)) + [min(keys) - 1, max(keys) + 1]:
        assert skl.bisect_key_right(k) == bisect.bisect_right(keys, k), k
        assert skl.bisect_key_left(k) == bisect.bisect_left(keys, k), k


def test_runs_crossing_sublists_small_load():
    rng = random.Random(7)
    for load in (4, 7, 10):
        skl = SortedKeyList(key=lambda v: v // 10)
        skl._reset(load)
        skl.update(rng.randrange(400) for _ in range(500))
        check(skl, skl._key)


def test_runs_crossing_sublists_default_load():
    rng = random.Random(11)
    skl = SortedKeyList((rng.randrange(30) for _ in range(20000)), key=lambda v: -v)
    check(skl, skl._key)


def test_bisect_key_alias_and_empty():
    skl = SortedKeyList(key=abs)
    assert skl.bisect_key_right(3) == 0
    skl._reset(4)
    skl.update([1, -1, 1, -1, 1, 2, 2, -2, 2, 3])
    assert skl.bisect_key(1) == skl.bisect_key_right(1) == 5
