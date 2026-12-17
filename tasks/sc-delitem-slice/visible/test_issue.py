import pytest
from sortedcontainers import SortedList


@pytest.mark.parametrize("step", [2, 3, -1, -2])
def test_delete_extended_slice_matches_list(step):
    values = list(range(30))
    sl = SortedList(values)
    ref = list(values)
    del ref[::step]
    del sl[::step]
    assert list(sl) == ref
