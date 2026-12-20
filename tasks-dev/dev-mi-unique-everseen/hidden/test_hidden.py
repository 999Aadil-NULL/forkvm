from more_itertools import unique_everseen


def test_unhashable_keys_mixed():
    data = [{"a": 1}, {"a": 1, "b": 2}, {"a": 2}, {"a": 1}]
    got = list(unique_everseen(data, key=lambda d: [d["a"]]))
    assert got == [{"a": 1}, {"a": 2}]


def test_unhashable_elements_without_key():
    assert list(unique_everseen([[1], [2], [1], [3], [2]])) == [[1], [2], [3]]


def test_mixed_hashable_and_unhashable_keys():
    data = [1, [1], 1, [1], 2, [2]]
    assert list(unique_everseen(data)) == [1, [1], 2, [2]]
    keyed = list(unique_everseen(["ab", "ac", "b"], key=lambda s: list(s[0])))
    assert keyed == ["ab", "b"]
