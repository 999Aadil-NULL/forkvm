from collections import OrderedDict

from toolz import merge_with


def test_single_dict_and_list_of_dicts():
    assert merge_with(list, {"a": 1}) == {"a": [1]}
    assert merge_with(list, [{"a": 1}, {"a": 2, "b": 3}]) == {"a": [1, 2], "b": [3]}
    assert merge_with(len, {"a": [1, 2]}) == {"a": 1}


def test_func_called_once_per_key():
    calls = []

    def f(vs):
        calls.append(list(vs))
        return sum(vs)

    assert merge_with(f, {"a": 1, "b": 2}, {"a": 3}, {"c": 5}) == {"a": 4, "b": 2, "c": 5}
    assert sorted(calls) == [[1, 3], [2], [5]]


def test_factory():
    r = merge_with(tuple, {"a": 1}, {"b": 2}, factory=OrderedDict)
    assert isinstance(r, OrderedDict) and r == OrderedDict([("a", (1,)), ("b", (2,))])


def test_empty():
    assert merge_with(sum) == {}
