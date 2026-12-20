from sortedcontainers import SortedDict


def test_delete_key_slice_keeps_dict_consistent():
    sd = SortedDict({"a": 1, "b": 2, "c": 3, "d": 4})
    del sd.keys()[:2]
    assert dict(sd) == {"c": 3, "d": 4}
    assert list(sd.keys()) == ["c", "d"]
    sd._check()


def test_delete_single_index_still_works():
    sd = SortedDict({"a": 1, "b": 2, "c": 3})
    del sd.keys()[1]
    assert dict(sd) == {"a": 1, "c": 3}
