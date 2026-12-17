import bisect

from sortedcontainers import SortedKeyList


def test_bisect_key_right_large_list_repeated_keys():
    skl = SortedKeyList((i % 30 for i in range(20000)), key=lambda v: v)
    keys = list(skl)
    for k in range(-1, 31):
        assert skl.bisect_key_right(k) == bisect.bisect_right(keys, k), k
