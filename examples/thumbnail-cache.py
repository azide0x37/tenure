"""Write a small OpenJ9 PHD v6 example with 256 thumbnails and 8 MiB of byte arrays.

All classes and addresses are invented. The arrays carry lengths only.
"""
import argparse
import struct
from pathlib import Path


def utf(text):
    raw = text.encode("ascii")
    return struct.pack(">H", len(raw)) + raw


def write_capture(out):
    # The J9 variant stores address differences in units of four bytes.
    last = 0

    def address(tag, flags, object_id):
        nonlocal last
        out.write(bytes([tag, flags]) + struct.pack(">i", (object_id - last) // 4))
        last = object_id

    def references(object_id, targets):
        out.write(struct.pack(">I", len(targets)))
        for target in targets:
            out.write(struct.pack(">i", (target - object_id) // 4))

    def class_record(object_id, name, parent, targets=()):
        address(6, 0xA0, object_id)
        out.write(struct.pack(">IQ", 32, parent) + utf(name))
        references(object_id, targets)

    def instance(object_id, class_id, targets):
        address(4, 0xA0, object_id)
        out.write(struct.pack(">Q", class_id))
        references(object_id, targets)

    out.write(utf("portable heap dump") + struct.pack(">II", 6, 5) + bytes([1, 2, 2]))
    cache = 0x3000
    entries = [0x4000 + i * 32 for i in range(256)]
    thumbnail_bytes = 32768
    arrays = [0x10000 + i * (thumbnail_bytes + 16) for i in range(len(entries))]

    class_record(0x1000, "java/lang/Object", 0)
    class_record(0x1100, "example/ThumbnailCache", 0x1000, [cache])
    class_record(0x1200, "example/CacheEntry", 0x1000)
    instance(cache, 0x1100, [entries[0]])
    for i, entry in enumerate(entries):
        targets = [arrays[i]]
        if i + 1 < len(entries):
            targets.append(entries[i + 1])
        instance(entry, 0x1200, targets)

    for array in arrays:
        # Compact byte[] record, four-byte address delta and length, then size in words.
        out.write(bytes([0x32]) + struct.pack(">iII", (array - last) // 4,
                                              thumbnail_bytes, (thumbnail_bytes + 16) // 4))
        last = array
    out.write(bytes([3]))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    with args.output.open("xb") as file:
        write_capture(file)
