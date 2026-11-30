# Long unicode escapes (`\UXXXXXXXX`) leave stray characters in strings

Parsing a basic string with an 8-digit unicode escape produces the right
character followed by junk:

```python
>>> import tomli
>>> tomli.loads('s = "smile \\U0001F600!"')
{'s': 'smile 😀F600!'}          # expected {'s': 'smile 😀!'}
```

Short escapes like `\u00E9` work.

**Where:** the bug is in `parse_hex_char` in `src/tomli/_parser.py`.
