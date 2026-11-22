import random

from sortedcontainers import SortedKeyList, SortedList


def test_extended_slices_match_list():
    rng = random.Random(3)
    for load in (4, 1000):
        for size in (0, 1, 5, 17, 60):
            for _ in range(30):
                values = sorted(rng.randrange(100) for _ in range(size))
                start = rng.choice([None, *range(-size - 2, size + 2)])
                stop = rng.choice([None, *range(-size - 2, size + 2)])
                step = rng.choice([None, -3, -2, -1, 1, 2, 3, 5])
                sl = SortedList(values)
                sl._reset(load)
                ref = list(values)
                del ref[start:stop:step]
                del sl[start:stop:step]
                assert list(sl) == ref, (values, start, stop, step)
                sl._check()


def test_key_list_and_single_index():
    skl = SortedKeyList(range(20), key=lambda v: -v)
    del skl[::3]
    ref = sorted(range(20), key=lambda v: -v)
    del ref[::3]
    assert list(skl) == ref
    sl = SortedList("abcde")
    del sl[2]
    assert list(sl) == ["a", "b", "d", "e"]
