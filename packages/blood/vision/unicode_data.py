"""Writes unicode_data.blood: the Unicode tables of the Python that runs in production.

    docker run --rm -i <python vision image> python - < unicode_data.py > unicode_data.blood
"""

import sys
import unicodedata


def ranges(test):
    out = []
    for code in range(sys.maxunicode + 1):
        if test(chr(code)):
            if out and out[-1][1] == code - 1:
                out[-1][1] = code
            else:
                out.append([code, code])
    return [value for pair in out for value in pair]


def table(name, values):
    lines = [f"pub const {name}: [u32; {len(values)}] = ["]
    for at in range(0, len(values), 12):
        lines.append("    " + ", ".join(str(value) for value in values[at : at + 12]) + ",")
    lines.append("]")
    print("\n".join(lines))


keys, ends, values = [], [], []
for code in range(sys.maxunicode + 1):
    char = chr(code)
    full = unicodedata.normalize("NFKD", char)
    # Canonical decompositions are in Blood's standard library.
    if full != unicodedata.normalize("NFD", char):
        keys.append(code)
        values.extend(ord(part) for part in full)
        ends.append(len(values))

sys.stdout.reconfigure(newline="\n")
print(f"/// Unicode {unicodedata.unidata_version}. Written by `unicode_data.py`.")
print("namespace vision.unicode_data\n")
print("/// Code points whose NFKD differs from their NFD, in order.")
table("COMPAT_KEYS", keys)
print("/// Where each one's NFKD ends in `COMPAT_VALUES`.")
table("COMPAT_ENDS", ends)
table("COMPAT_VALUES", values)
print("/// First and last code point of each run for which `str.isalnum` holds.")
table("ALNUM", ranges(str.isalnum))
print("/// The same for `\\d`.")
table("DIGITS", ranges(str.isdecimal))
