import argparse
import hashlib
from pathlib import Path
import struct


CTYPE_SHA256 = "8d1401ee710ca9f0e123e38dff897dd26138cb118960c8239bfe76baaa4c25a1"
CLASS_NAMES = (
    b"upper", b"lower", b"alpha", b"digit", b"xdigit", b"space", b"print",
    b"graph", b"blank", b"cntrl", b"punct", b"alnum", b"combining", b"combining_level3",
)


def word(data, offset):
    return struct.unpack_from("<I", data, offset)[0]


def character_class(table):
    block_shift, bound, row_shift, row_mask, word_mask = struct.unpack_from("<5I", table)
    for block in range(bound):
        rows = word(table, 20 + 4 * block)
        if rows == 0:
            continue
        for row in range(row_mask + 1):
            words = word(table, rows + 4 * row)
            if words == 0:
                continue
            for index in range(word_mask + 1):
                mask = word(table, words + 4 * index)
                start = (block << block_shift) | (row << row_shift) | (index << 5)
                while mask:
                    lowest_bit = mask & -mask
                    yield start + lowest_bit.bit_length() - 1
                    mask ^= lowest_bit


def locale_offsets(data):
    digest = hashlib.sha256(data).hexdigest()
    if digest != CTYPE_SHA256:
        raise ValueError(f"Expected the CentOS 8.5.2111 C.utf8 LC_CTYPE, got SHA-256 {digest}")
    count = word(data, 4)
    return struct.unpack_from(f"<{count}I", data, 8)


def serialize(data, offsets):
    names = tuple(data[offsets[10]:offsets[11]].rstrip(b"\0").split(b"\0"))
    if names != CLASS_NAMES:
        raise ValueError(f"Unexpected character class names {names!r}")
    class_offset = word(data, offsets[17])
    masks = [0] * 0x110000
    for index, offset in enumerate(offsets[class_offset:class_offset + len(names)]):
        for codepoint in character_class(memoryview(data)[offset:]):
            masks[codepoint] |= 1 << index
    output = bytearray()
    previous = None
    for codepoint, mask in enumerate(masks):
        if mask != previous:
            output.extend(struct.pack("<IH", codepoint, mask))
            previous = mask
    return output


def character_map(table):
    block_shift, bound, row_shift, row_mask, column_mask = struct.unpack_from("<5I", table)
    for block in range(bound):
        rows = word(table, 20 + 4 * block)
        if rows == 0:
            continue
        for row in range(row_mask + 1):
            columns = word(table, rows + 4 * row)
            if columns == 0:
                continue
            deltas = struct.unpack_from(f"<{column_mask + 1}i", table, columns)
            start = (block << block_shift) | (row << row_shift)
            for column, delta in enumerate(deltas):
                if delta:
                    codepoint = start + column
                    yield codepoint, codepoint + delta


def serialize_case_maps(data, offsets):
    names = tuple(data[offsets[11]:offsets[12]].rstrip(b"\0").split(b"\0"))
    if names[:2] != (b"toupper", b"tolower"):
        raise ValueError(f"Unexpected character map names {names!r}")
    map_offset = word(data, offsets[18])
    upper = dict(character_map(memoryview(data)[offsets[map_offset]:]))
    lower = dict(character_map(memoryview(data)[offsets[map_offset + 1]:]))
    return b"".join(
        struct.pack("<III", codepoint, upper.get(codepoint, codepoint), lower.get(codepoint, codepoint))
        for codepoint in sorted(upper.keys() | lower.keys())
    )


def main():
    parser = argparse.ArgumentParser(
        description="Extract character classes and case maps from the fixed CentOS C.utf8 LC_CTYPE."
    )
    parser.add_argument("input", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--case-maps", type=Path)
    arguments = parser.parse_args()
    data = arguments.input.read_bytes()
    offsets = locale_offsets(data)
    arguments.output.write_bytes(serialize(data, offsets))
    if arguments.case_maps is not None:
        arguments.case_maps.write_bytes(serialize_case_maps(data, offsets))


if __name__ == "__main__":
    main()
