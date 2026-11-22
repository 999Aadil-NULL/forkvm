from toolz import merge_with


def test_unique_keys_go_through_func():
    assert merge_with(tuple, {"a": 1, "b": 2}, {"b": 3, "c": 4}) == {"a": (1,), "b": (2, 3), "c": (4,)}


def test_shared_keys():
    assert merge_with(sum, {1: 1, 2: 2}, {1: 10, 2: 20}) == {1: 11, 2: 22}
