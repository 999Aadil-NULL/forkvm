import pytest
from sortedcontainers import SortedDict


@pytest.mark.parametrize("sl", [slice(None), slice(1, 4), slice(None, None, 2), slice(-3, None), slice(5, 1, -2)])
@pytest.mark.parametrize("view", ["keys", "items", "values"])
def test_view_slice_delete_matches_list(sl, view):
    data = {k: i for i, k in enumerate("abcdefgh")}
    sd = SortedDict(data)
    ref = sorted(data)
    del ref[sl]
    del getattr(sd, view)()[sl]
    sd._check()
    assert list(sd) == ref
    assert dict(sd) == {k: data[k] for k in ref}


def test_empty_slice_is_a_no_op():
    sd = SortedDict({"a": 1})
    del sd.keys()[5:]
    assert dict(sd) == {"a": 1}
