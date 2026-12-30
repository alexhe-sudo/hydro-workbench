"""Pure standard-library BLAKE3 (default 32-byte hash) for offline pack hashing.

Matches the Rust `blake3` crate output used by `hydro-host` so that packs built
by this Python tool can be verified by the read-only Rust loader and vice versa.
"""

IV = [
    0x6A09E667,
    0xBB67AE85,
    0x3C6EF372,
    0xA54FF53A,
    0x510E527F,
    0x9B05688C,
    0x1F83D9AB,
    0x5BE0CD19,
]

MSG_PERMUTATION = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8]

CHUNK_START = 1
CHUNK_END = 2
PARENT = 4
ROOT = 8

_MASK = 0xFFFFFFFF


def _rotr(value, count):
    return ((value >> count) | (value << (32 - count))) & _MASK


def _g(state, a, b, c, d, mx, my):
    state[a] = (state[a] + state[b] + mx) & _MASK
    state[d] = _rotr(state[d] ^ state[a], 16)
    state[c] = (state[c] + state[d]) & _MASK
    state[b] = _rotr(state[b] ^ state[c], 12)
    state[a] = (state[a] + state[b] + my) & _MASK
    state[d] = _rotr(state[d] ^ state[a], 8)
    state[c] = (state[c] + state[d]) & _MASK
    state[b] = _rotr(state[b] ^ state[c], 7)


def _round(state, m):
    _g(state, 0, 4, 8, 12, m[0], m[1])
    _g(state, 1, 5, 9, 13, m[2], m[3])
    _g(state, 2, 6, 10, 14, m[4], m[5])
    _g(state, 3, 7, 11, 15, m[6], m[7])
    _g(state, 0, 5, 10, 15, m[8], m[9])
    _g(state, 1, 6, 11, 12, m[10], m[11])
    _g(state, 2, 7, 8, 13, m[12], m[13])
    _g(state, 3, 4, 9, 14, m[14], m[15])


def _permute(m):
    return [m[index] for index in MSG_PERMUTATION]


def compress(cv, block_words, counter, block_len, flags):
    state = list(cv) + IV[:4] + [
        counter & _MASK,
        (counter >> 32) & _MASK,
        block_len,
        flags,
    ]
    m = list(block_words)
    for round_index in range(7):
        _round(state, m)
        if round_index < 6:
            m = _permute(m)
    out = [0] * 16
    for i in range(8):
        out[i] = state[i] ^ state[i + 8]
        out[i + 8] = state[i + 8] ^ cv[i]
    return out


def _words_from_block(block):
    padded = block + b"\x00" * (64 - len(block))
    return list(struct_unpack_words(padded))


def struct_unpack_words(padded):
    import struct

    return struct.unpack("<16I", padded)


class _Output:
    __slots__ = ("cv", "words", "counter", "block_len", "flags")

    def __init__(self, cv, words, counter, block_len, flags):
        self.cv = list(cv)
        self.words = list(words)
        self.counter = counter
        self.block_len = block_len
        self.flags = flags

    def chaining_value(self):
        return compress(
            self.cv, self.words, self.counter, self.block_len, self.flags
        )[:8]

    def root_bytes(self, length=32):
        import struct

        out = bytearray()
        output_counter = 0
        while len(out) < length:
            words = compress(
                self.cv,
                self.words,
                output_counter,
                self.block_len,
                self.flags | ROOT,
            )
            out.extend(struct.pack("<16I", *words))
            output_counter += 1
        return bytes(out[:length])


def _chunk_output(chunk, chunk_counter):
    if len(chunk) == 0:
        blocks = [b""]
    else:
        blocks = [chunk[i : i + 64] for i in range(0, len(chunk), 64)]
    cv = list(IV)
    for index, block in enumerate(blocks):
        flags = 0
        if index == 0:
            flags |= CHUNK_START
        if index == len(blocks) - 1:
            flags |= CHUNK_END
        words = _words_from_block(block)
        if index == len(blocks) - 1:
            return _Output(cv, words, chunk_counter, len(block), flags)
        cv = compress(cv, words, chunk_counter, len(block), flags)[:8]
    raise AssertionError("unreachable")


def _parent_output(left_cv, right_cv):
    return _Output(IV, list(left_cv) + list(right_cv), 0, 64, PARENT)


def blake3(data):
    if isinstance(data, str):
        data = data.encode("utf-8")
    if len(data) == 0:
        return _chunk_output(b"", 0).root_bytes(32)
    cv_stack = []
    chunk_counter = 0
    offset = 0
    while len(data) - offset > 1024:
        chunk = data[offset : offset + 1024]
        output = _chunk_output(chunk, chunk_counter)
        cv = output.chaining_value()
        total_chunks = chunk_counter + 1
        while total_chunks % 2 == 0:
            left = cv_stack.pop()
            cv = _parent_output(left, cv).chaining_value()
            total_chunks //= 2
        cv_stack.append(cv)
        chunk_counter += 1
        offset += 1024
    output = _chunk_output(data[offset:], chunk_counter)
    while cv_stack:
        left = cv_stack.pop()
        output = _parent_output(left, output.chaining_value())
    return output.root_bytes(32)


def blake3_hex(data):
    return blake3(data).hex()


if __name__ == "__main__":
    assert (
        blake3_hex(b"")
        == "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
    )
    assert (
        blake3_hex(b"abc")
        == "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
    )
    print("blake3 self-test ok")
