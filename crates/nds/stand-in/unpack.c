// The unpacking functions that games use seldom, and GetCRC16, written after GBATEK's description
// of what each call does. entries.S calls them; what they return goes to r0.

typedef unsigned char u8;
typedef unsigned short u16;
typedef unsigned u32;
typedef int s32;

#define READ8(at) (*(const volatile u8 *)(at))
#define READ16(at) (*(const volatile u16 *)(at))
#define READ32(at) (*(const volatile u32 *)(at))
#define WRITE8(at) (*(volatile u8 *)(at))
#define WRITE16(at) (*(volatile u16 *)(at))
#define WRITE32(at) (*(volatile u32 *)(at))

// The game's functions for data that isn't in memory, each ARM or Thumb.
struct calls {
    u32 open, close, get8, get16, get32;
};

#ifdef ARM9
static inline u32 call_game(u32 a, u32 b, u32 c, u32 function) {
    return ((u32(*)(u32, u32, u32))function)(a, b, c);
}
#else
u32 call_game(u32 a, u32 b, u32 c, u32 function);
#endif

// Whether the ARM7's BIOS refuses to read a source: if it starts or ends inside the BIOS. The
// end may go round to 0.
static inline u32 refused(u32 from, u32 length) {
#ifdef ARM9
    (void)from, (void)length;
    return 0;
#else
    return from < 0x4000 || from + length < 0x4000;
#endif
}

// The remainders of 0 to 15 after four bits.
#define BIT(crc) ((crc) >> 1 ^ ((crc) & 1) * 0xA001)
#define NIBBLE(n) BIT(BIT(BIT(BIT(n))))
#define FOUR(n) NIBBLE(n), NIBBLE(n + 1), NIBBLE(n + 2), NIBBLE(n + 3)
static const u16 remainders[16] = {FOUR(0), FOUR(4), FOUR(8), FOUR(12)};

u32 crc16(u32 crc, u32 from, u32 length) {
    crc &= 0xFFFF;
    for (; length; length--) {
        crc ^= READ8(from++);
        crc = crc >> 4 ^ remainders[crc & 15];
        crc = crc >> 4 ^ remainders[crc & 15];
    }
    return crc;
}

struct unpacking {
    u16 length;
    u8 from_width, to_width;
    u32 offset;  // its top bit has it added to zeros too
};

void unpack_bits(u32 from, u32 to, const struct unpacking *how) {
    u32 length = how->length;
    u32 from_width = how->from_width, to_width = how->to_width;
    // Units of no bits would never get to a byte's end.
    if (!from_width || refused(from, length)) return;
    u32 offset = how->offset & 0x7FFFFFFF, zeros_too = how->offset >> 31;
    u32 mask = (1 << from_width) - 1;
    u32 word = 0, filled = 0;
    for (; length; length--) {
        u32 byte = READ8(from++);
        for (u32 at = 0; at < 8; at += from_width) {
            u32 unit = byte >> at & mask;
            if (unit || zeros_too) unit += offset;
            word |= unit << filled;
            filled += to_width;
            if (filled >= 32) {
                WRITE32(to) = word;
                to += 4;
                word = 0;
                filled = 0;
            }
        }
    }
}

// Writes byte n of the output, for video memory: in halfwords, each when its second byte comes.
// `held` keeps the first.
static inline void put16(u32 to, u32 n, u32 byte, u32 *held) {
    if (n & 1)
        WRITE16(to + n - 1) = *held | byte << 8;
    else
        *held = byte;
}

static u32 finish(const struct calls *calls, u32 at, u32 size) {
    if (calls->close) {
        s32 error = call_game(at, 0, 0, calls->close);
        if (error < 0) return error;
    }
    return size;
}

u32 unpack_lz77(u32 from, u32 to, u32 parameter, const struct calls *calls) {
    s32 header = call_game(from, to, parameter, calls->open);
    if (header < 0) return header;
    from += 4;
    u32 size = header >> 8, held = 0;
    // The next block's flag is bit 8, with the others below it and then a 1.
    u32 flags = 0x80;
    for (u32 n = 0; n < size;) {
        flags <<= 1;
        if (!(flags & 0xFF)) flags = call_game(from++, 0, 0, calls->get8) << 1 | 1;
        u32 first = call_game(from++, 0, 0, calls->get8) & 0xFF;
        if (!(flags & 0x100)) {
            put16(to, n++, first, &held);
            continue;
        }
        u32 second = call_game(from++, 0, 0, calls->get8) & 0xFF;
        u32 back = ((first & 15) << 8 | second) + 1;
        for (u32 count = (first >> 4) + 3; count && n < size; count--) {
            // A byte that is held isn't there yet, which the console's data has to allow for.
            u32 at = to + n - back;
            put16(to, n++, READ16(at & ~1) >> (at & 1) * 8 & 0xFF, &held);
        }
    }
    return finish(calls, from, size);
}

u32 unpack_runs(u32 from, u32 to, u32 parameter, const struct calls *calls) {
    s32 header = call_game(from, to, parameter, calls->open);
    if (header < 0) return header;
    from += 4;
    u32 size = header >> 8, held = 0;
    for (u32 n = 0; n < size;) {
        u32 flag = call_game(from++, 0, 0, calls->get8);
        u32 same = flag & 0x80, count = (flag & 0x7F) + (same ? 3 : 1);
        u32 byte = 0;
        for (u32 i = 0; i < count && n < size; i++) {
            if (!same || !i) byte = call_game(from++, 0, 0, calls->get8) & 0xFF;
            put16(to, n++, byte, &held);
        }
    }
    return finish(calls, from, size);
}

void unpack_runs_bytes(u32 from, u32 to) {
    u32 left = READ32(from) >> 8;
    if (refused(from, left)) return;
    from += 4;
    while (left) {
        u32 flag = READ8(from++);
        u32 same = flag & 0x80, count = (flag & 0x7F) + (same ? 3 : 1);
        if (count > left) count = left;
        left -= count;
        if (same) {
            u32 byte = READ8(from++);
            do WRITE8(to++) = byte;
            while (--count);
        } else {
            do WRITE8(to++) = READ8(from++);
            while (--count);
        }
    }
}

// `tree` is the game's buffer: the tree is jumped about in, and the source may only give one byte
// after another.
u32 unpack_huffman(u32 from, u32 to, u8 *tree, const struct calls *calls) {
    s32 header = call_game(from, to, (u32)tree, calls->open);
    if (header < 0) return header;
    from += 4;
    u32 size = header >> 8, width = header & 15;
    // Units of no bits would never fill a word: there is nothing to unpack.
    if (!width) return finish(calls, from, 0);
    u32 last = 0;
    for (u32 n = 0; n <= last; n++) {
        tree[n] = call_game(from++, 0, 0, calls->get8);
        if (!n) last = tree[0] * 2 + 1;
    }

    u32 word = 0, filled = 0;
    u32 bits = 0, bits_left = 0;
    u32 node = 1;
    for (u32 written = 0; written < size;) {
        if (!bits_left) {
            bits = call_game(from, 0, 0, calls->get32);
            from += 4;
            bits_left = 32;
        }
        u32 one = bits >> 31, here = tree[node];
        bits <<= 1;
        bits_left--;
        node = (node & ~1) + (here & 0x3F) * 2 + 2 + one;
        // Bit 7 is for a 0's child, bit 6 for a 1's: whether it is data.
        if (!(here << one & 0x80)) continue;
        word |= tree[node] << filled;
        node = 1;
        filled += width;
        if (filled >= 32) {
            WRITE32(to) = word;
            to += 4;
            written += 4;
            word = 0;
            filled = 0;
        }
    }
    return finish(calls, from, size);
}

#ifdef ARM9
void undo_diff8(u32 from, u32 to) {
    u32 sum = 0;
    for (u32 left = READ32(from) >> 8; left; left--) {
        sum += READ8(from + 4);
        from++;
        WRITE8(to++) = sum;
    }
}

void undo_diff16(u32 from, u32 to) {
    u32 sum = 0;
    for (u32 left = READ32(from) >> 9; left; left--) {
        sum += READ16(from + 4);
        from += 2;
        WRITE16(to) = sum;
        to += 2;
    }
}
#endif
