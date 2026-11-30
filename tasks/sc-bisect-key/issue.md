# `SortedKeyList.bisect_key_right` is wrong for large lists with repeated keys

On big lists with many equal keys, `bisect_key_right(k)` sometimes returns an
index in the middle of the run of items whose key is `k`, instead of the
position just after the last of them. Small lists look fine, which makes this
hard to reproduce in a quick REPL session; it shows up in our data pipeline
with tens of thousands of items and few distinct keys. `bisect_key_left`
looks correct.

**Where:** the bug is in `SortedKeyList.bisect_key_right` in `sortedcontainers/sortedlist.py`.
