from more_itertools import unique_everseen


def test_unhashable_key_values_are_deduplicated():
    data = [[1, 2], [1, 3], [2, 4]]
    assert list(unique_everseen(data, key=lambda x: [x[0]])) == [[1, 2], [2, 4]]


def test_hashable_key_still_works():
    assert list(unique_everseen("ABBCcAD", str.lower)) == ["A", "B", "C", "D"]
