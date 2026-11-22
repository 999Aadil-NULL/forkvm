# Deleting an extended slice from a `SortedList` removes the wrong items

`del sl[::2]` and similar extended-slice deletions remove the wrong elements,
and sometimes raise `IndexError`. Plain `del sl[i]` and contiguous
`del sl[a:b]` work as expected. The result should match what deleting the same
slice from a plain sorted `list` gives.
