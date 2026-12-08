use serde::Serialize;

use crate::{BaseKind, Endian, decoder::Value, error::BufferLimitError};

/// The kind of buffer that a Decoder is currently operating on, which can be used to provide more context in error messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BufferKind {
    /// Original input buffer (e.g. the entire input to a [`Decoder`](crate::decoder::Decoder))
    Input,
    /// Sub-buffer slice created by a [`Decoder::Slice`](crate::decoder::Decoder::Slice) operation
    Slice,
    /// Generated `View` buffer being read by a `ViewFormat`-derived `Decoder` (or [`Decoder::ParseFromView`](crate::decoder::Decoder::ParseFromView))
    View,
    /// Value-level byte-array buffer being decoded through a [`Decoder::DecodeBytes`](crate::decoder::Decoder::DecodeBytes) operation
    Value,
}

impl std::fmt::Display for BufferKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input => write!(f, "input-stream"),
            Self::Slice => write!(f, "slice"),
            Self::View => write!(f, "buffer-view"),
            Self::Value => write!(f, "byte-array"),
        }
    }
}

impl std::ops::BitAnd for BufferKind {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self::Output {
        match (self, rhs) {
            (BufferKind::Value, _) | (_, BufferKind::Value) => BufferKind::Value,
            (BufferKind::Slice, _) | (_, BufferKind::Slice) => BufferKind::Slice,
            (BufferKind::View, _) | (_, BufferKind::View) => BufferKind::View,
            (BufferKind::Input, BufferKind::Input) => BufferKind::Input,
        }
    }
}

impl std::ops::BitAndAssign for BufferKind {
    fn bitand_assign(&mut self, rhs: Self) {
        *self = *self & rhs;
    }
}

/// 'Input buffer' type used in interpreter-mode ([`Decoder`](crate::decoder::Decoder), [`Program`](crate::decoder::Program))
///
/// Associated lifetime is the lifetime of the borrowed buffer-data.
#[derive(Copy, Clone, Serialize)]
pub struct ReadCtxt<'a> {
    /// Underlying input bytes
    ///
    /// Trailing bytes may be trimmed for slicing purposes, but leading bytes are not dropped as input advances.
    #[serde(skip)]
    pub input: &'a [u8],
    /// Offset into `input` where the read-cursor currently lies.
    ///
    /// Allowed to reach `input.len()`, but any subsequent byte-reads will fail in that position.
    pub offset: usize,
    /// Provenance marker used to improve specifity of debugging messages
    #[serde(skip)]
    pub kind: BufferKind,
}

impl<'a> std::fmt::Debug for ReadCtxt<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ReadCtxt {{ input: [_; {}], offset: {} }}",
            self.input.len(),
            self.offset
        )
    }
}

impl<'a> ReadCtxt<'a> {
    pub fn new(input: &'a [u8]) -> ReadCtxt<'a> {
        let offset = 0;
        ReadCtxt {
            input,
            offset,
            kind: BufferKind::Input,
        }
    }

    /// Identical to [`ReadCtxt::new`], but sets the `kind` to `BufferKind::Value` instead of `BufferKind::Input`.
    pub fn from_value(bytes: &'a [u8]) -> ReadCtxt<'a> {
        let offset = 0;
        ReadCtxt {
            input: bytes,
            offset,
            kind: BufferKind::Value,
        }
    }

    /// Creates a new copy of `self` that denotes it is to be treated as a view-buffer.
    pub fn as_view(&self) -> ReadCtxt<'a> {
        ReadCtxt {
            kind: self.kind & BufferKind::View,
            ..*self
        }
    }

    pub fn remaining(&self) -> &'a [u8] {
        &self.input[self.offset..]
    }

    /// Creates a new `ReadCtxt` with the same `input` as the current `ReadCtxt`, but with an `offset` of `n`.
    ///
    /// The new `ReadCtxt` is only created if `n` is a valid offset into the `input` slice.
    pub fn seek_to(&self, n: usize) -> Option<ReadCtxt<'a>> {
        if n <= self.input.len() {
            Some(ReadCtxt { offset: n, ..*self })
        } else {
            None
        }
    }

    /// Splits the current `ReadCtxt` at the given position relative to the current offset,
    /// returning a tuple of two `ReadCtxt` instances if the split is valid.
    ///
    /// The first `ReadCtxt` contains the range from the current offset to `offset + n`,
    /// and the second `ReadCtxt` starts at `offset + n` and extends to the end of the input.
    ///
    /// Returns `None` if the specified position is out of bounds, i.e., if `offset + n`
    /// exceeds the length of the input (including when it overflows `usize`, as an `n` read from
    /// the input can).
    pub fn split_at(&self, n: usize) -> Option<(ReadCtxt<'a>, ReadCtxt<'a>)> {
        let mid = self.offset.checked_add(n)?;
        if mid <= self.input.len() {
            let fst = ReadCtxt {
                input: &self.input[..mid],
                ..*self
            };
            let snd = ReadCtxt {
                offset: mid,
                ..*self
            };
            Some((fst, snd))
        } else {
            None
        }
    }

    pub(crate) fn skip_remainder(&self) -> ReadCtxt<'a> {
        let offset = self.input.len();
        ReadCtxt { offset, ..*self }
    }
}

impl<'a> ReadCtxt<'a> {
    pub fn read_byte(&self) -> Option<(u8, ReadCtxt<'a>)> {
        if self.offset < self.input.len() {
            let b = self.input[self.offset];
            Some((
                b,
                ReadCtxt {
                    offset: self.offset + 1,
                    ..*self
                },
            ))
        } else {
            None
        }
    }

    pub fn read_u16be(&self) -> Option<(u16, ReadCtxt<'a>)> {
        const SZ: usize = std::mem::size_of::<u16>();
        if self.offset + SZ <= self.input.len() {
            let raw = &self.input[self.offset..self.offset + SZ];
            Some((
                u16::from_be_bytes(raw.try_into().unwrap()),
                ReadCtxt {
                    offset: self.offset + SZ,
                    ..*self
                },
            ))
        } else {
            None
        }
    }

    pub fn read_u16le(&self) -> Option<(u16, ReadCtxt<'a>)> {
        const SZ: usize = std::mem::size_of::<u16>();
        if self.offset + SZ <= self.input.len() {
            let raw = &self.input[self.offset..self.offset + SZ];
            Some((
                u16::from_le_bytes(raw.try_into().unwrap()),
                ReadCtxt {
                    offset: self.offset + SZ,
                    ..*self
                },
            ))
        } else {
            None
        }
    }
    pub fn read_u32be(&self) -> Option<(u32, ReadCtxt<'a>)> {
        const SZ: usize = std::mem::size_of::<u32>();
        if self.offset + SZ <= self.input.len() {
            let raw = &self.input[self.offset..self.offset + SZ];
            Some((
                u32::from_be_bytes(raw.try_into().unwrap()),
                ReadCtxt {
                    offset: self.offset + SZ,
                    ..*self
                },
            ))
        } else {
            None
        }
    }

    pub fn read_u32le(&self) -> Option<(u32, ReadCtxt<'a>)> {
        const SZ: usize = std::mem::size_of::<u32>();
        if self.offset + SZ <= self.input.len() {
            let raw = &self.input[self.offset..self.offset + SZ];
            Some((
                u32::from_le_bytes(raw.try_into().unwrap()),
                ReadCtxt {
                    offset: self.offset + SZ,
                    ..*self
                },
            ))
        } else {
            None
        }
    }

    pub fn read_u64be(&self) -> Option<(u64, ReadCtxt<'a>)> {
        const SZ: usize = std::mem::size_of::<u64>();
        if self.offset + SZ <= self.input.len() {
            let raw = &self.input[self.offset..self.offset + SZ];
            Some((
                u64::from_be_bytes(raw.try_into().unwrap()),
                ReadCtxt {
                    offset: self.offset + SZ,
                    ..*self
                },
            ))
        } else {
            None
        }
    }

    pub fn read_u64le(&self) -> Option<(u64, ReadCtxt<'a>)> {
        const SZ: usize = std::mem::size_of::<u64>();
        if self.offset + SZ <= self.input.len() {
            let raw = &self.input[self.offset..self.offset + SZ];
            Some((
                u64::from_le_bytes(raw.try_into().unwrap()),
                ReadCtxt {
                    offset: self.offset + SZ,
                    ..*self
                },
            ))
        } else {
            None
        }
    }
}

impl<'a> ReadCtxt<'a> {
    pub fn mark_slice(self) -> Self {
        match self.kind {
            BufferKind::Input | BufferKind::View => ReadCtxt {
                kind: BufferKind::Slice,
                ..self
            },
            BufferKind::Slice => self,
            BufferKind::Value => self,
        }
    }

    /// Core utility for performing a base-kind read, usable as the internal implementation for
    /// the `read_base` functions defined in each of the modules `crate::decoder` and `crate::loc_decoder`.
    pub(crate) fn read_base(
        self,
        kind: BaseKind<Endian>,
    ) -> Result<(Value, Self), crate::error::BufferLimitError> {
        match kind {
            BaseKind::U8 => {
                let Some((byte, new_buf)) = self.read_byte() else {
                    return Err(self.kind.overbyte(self.offset));
                };
                Ok((Value::U8(byte), new_buf))
            }
            BaseKind::U16BE => {
                let Some((val, new_buf)) = self.read_u16be() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::U16(val), new_buf))
            }
            BaseKind::U16LE => {
                let Some((val, new_buf)) = self.read_u16le() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::U16(val), new_buf))
            }

            BaseKind::U32BE => {
                let Some((val, new_buf)) = self.read_u32be() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::U32(val), new_buf))
            }
            BaseKind::U32LE => {
                let Some((val, new_buf)) = self.read_u32le() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::U32(val), new_buf))
            }
            BaseKind::U64BE => {
                let Some((val, new_buf)) = self.read_u64be() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::U64(val), new_buf))
            }
            BaseKind::U64LE => {
                let Some((val, new_buf)) = self.read_u64le() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::U64(val), new_buf))
            }

            BaseKind::I8 => {
                let Some((byte, new_buf)) = self.read_byte() else {
                    return Err(self.kind.overbyte(self.offset));
                };
                Ok((Value::numeric_const(byte as i8), new_buf))
            }
            BaseKind::I16Ext(Endian::Be) => {
                let Some((val, new_buf)) = self.read_u16be() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::numeric_const(val as i16), new_buf))
            }
            BaseKind::I16Ext(Endian::Le) => {
                let Some((val, new_buf)) = self.read_u16le() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::numeric_const(val as i16), new_buf))
            }
            BaseKind::I32Ext(Endian::Be) => {
                let Some((val, new_buf)) = self.read_u32be() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::numeric_const(val as i32), new_buf))
            }
            BaseKind::I32Ext(Endian::Le) => {
                let Some((val, new_buf)) = self.read_u32le() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::numeric_const(val as i32), new_buf))
            }
            BaseKind::I64Ext(Endian::Be) => {
                let Some((val, new_buf)) = self.read_u64be() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::numeric_const(val as i64), new_buf))
            }
            BaseKind::I64Ext(Endian::Le) => {
                let Some((val, new_buf)) = self.read_u64le() else {
                    return Err(self.kind.overrun(kind.size(), self.offset));
                };
                Ok((Value::numeric_const(val as i64), new_buf))
            }
        }
    }
}

/// The most bytes a bits-mode [`ReadStream`] holds, so that `input.len() * 8` cannot overflow
/// `usize` (see [`ReadStream::enter_bits`]).
const MAX_BITS_INPUT: usize = usize::MAX / 8;

/// Wrapper around `ReadCtxt<'a>` that stores extra `Decoder`-specific metadata
/// to avoid duplicating buffers for specialized parses.
///
/// In byte-mode, `ctxt` is used exactly as a standalone `ReadCtxt` would be.
///
/// In bits-mode, `ctxt.input` is re-sliced to begin at the byte where bits-mode was entered,
/// and `ctxt.offset` is the bit-level cursor relative to that byte; the upper bound for the
/// cursor is `ctxt.input.len() * 8 - trim` (see [`BinaryMode::Bits`]), which cannot overflow, as
/// [`ReadStream::enter_bits`] caps `ctxt.input` at `usize::MAX / 8` bytes. Reusing `ctxt`'s own
/// fields this way keeps `BinaryMode` to one byte, so `ReadStream` is only one word larger
/// than `ReadCtxt`, which matters because it is passed by value through every parse frame.
#[derive(Debug, Clone, Copy)]
pub struct ReadStream<'a> {
    /// Internal `ctxt` we are operating on
    ctxt: ReadCtxt<'a>,
    /// Control-flag that allows for on-the-fly bits-mode switching without buffer duplication.
    mode: BinaryMode,
}

#[derive(Debug, Clone, Copy, Default)]
enum BinaryMode {
    /// Standard mode used for all conventional byte-streams
    #[default]
    Bytes,
    /// Specialized bit-stream passed as input to parsers within a [`Decoder::Bits`](crate::decoder::Decoder::Bits) context
    Bits {
        /// Number of trailing bits of the last byte of `ctxt.input` that lie beyond the end of the
        /// associated bit-stream (i.e. the cursor bound is `ctxt.input.len() * 8 - trim`)
        ///
        /// Typically `0`, except when a [`ReadStream::split_at`] call created a partition-point partway into a byte;
        /// in that case, the left-partition's `trim` value indicates how many trailing bits of the final byte actually
        /// belong to the right-partition
        trim: Trim,
    },
}

/// A number of bits in `0..8`, as used by [`BinaryMode::Bits`].
///
/// Being a fieldless enum, its only valid bit-patterns are `0..=7`, which enforces the `< 8`
/// invariant in the type and leaves the remaining byte values as a niche: `BinaryMode` stores
/// `Bytes` in one of them instead of in a separate tag, so it is a single byte.
///
/// Converting to an integer is a plain `as` cast, and [`Trim::from_low_bits`] compiles to a mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Trim {
    T0 = 0,
    T1,
    T2,
    T3,
    T4,
    T5,
    T6,
    T7,
}

impl Trim {
    /// Returns the `Trim` equal to the low three bits of `n`, i.e. `n % 8`.
    const fn from_low_bits(n: usize) -> Trim {
        match n & 7 {
            0 => Trim::T0,
            1 => Trim::T1,
            2 => Trim::T2,
            3 => Trim::T3,
            4 => Trim::T4,
            5 => Trim::T5,
            6 => Trim::T6,
            _ => Trim::T7,
        }
    }
}

impl<'a> ReadStream<'a> {
    /// Wraps a `ReadCtxt` into a (byte-mode) `ReadStream`
    pub fn from_ctxt(ctxt: ReadCtxt<'a>) -> Self {
        Self {
            ctxt,
            mode: Default::default(),
        }
    }

    /// Unwraps a (byte-mode) `ReadStream` into its underlying `ReadCtxt`
    pub fn into_ctxt(self) -> ReadCtxt<'a> {
        debug_assert!(
            matches!(self.mode, BinaryMode::Bytes),
            "into_ctxt only valid in byte-mode"
        );
        self.ctxt
    }

    /// Constructs a `ReadStream` directly from `&[u8]`, via [`ReadCtxt::from_value`].
    pub fn from_value(bytes: &'a [u8]) -> Self {
        Self::from_ctxt(ReadCtxt::from_value(bytes))
    }

    /// Returns the offset of the virtual cursor of `self`, depending on the binary mode it is in.
    ///
    /// For byte-mode, this will be precisely [`ReadCtxt::offset`]
    ///
    /// For bits-mode, this will be the number of bit-positions advanced since we entered Bits-mode.
    ///
    /// Both are stored in `ctxt.offset`, so this does not need to inspect the mode.
    pub fn offset(&self) -> usize {
        self.ctxt.offset
    }

    /// Returns the `BufferKind` of the underlying [`ReadCtxt`].
    pub fn kind(&self) -> BufferKind {
        self.ctxt.kind
    }

    /// Flags the underlying [`ReadCtxt`] as having [`BufferKind`] `kind`, `OR`-ing with its original
    /// kind so the more-specific of the two is what is ultimately reported in any error messages.
    pub fn mark_kind(&mut self, kind: BufferKind) {
        self.ctxt.kind &= kind
    }

    /// Overall length of the buffer (in the mode-depedent unit), which is the largest value we can legally
    /// advance the internal offset to.
    ///
    /// For byte-mode, this will be the overall length of [`ReadCtxt::input`]
    ///
    /// For bits-mode, this will be the max bit-offset, `ctxt.input.len() * 8 - trim`.
    pub fn len(&self) -> usize {
        match self.mode {
            BinaryMode::Bytes => self.ctxt.input.len(),
            BinaryMode::Bits { trim } => self.ctxt.input.len() * 8 - trim as usize,
        }
    }

    /// Analogue to [`ReadCtxt::read_byte`], with bits-mode specialization.
    pub fn read_byte(self) -> Option<(u8, Self)> {
        let ReadStream { ctxt, mode } = self;
        match mode {
            BinaryMode::Bytes => {
                let (b, ret) = ctxt.read_byte()?;
                Some((b, Self { ctxt: ret, mode }))
            }
            BinaryMode::Bits { .. } => {
                let pos = ctxt.offset;
                if pos < self.len() {
                    // index into `input` of the byte we are reading within
                    let ix = pos / 8;
                    // which bit we select from the byte in question
                    let r = pos % 8;

                    let b = (ctxt.input[ix] >> r) & 1;
                    let ctxt = ReadCtxt {
                        offset: pos + 1,
                        ..ctxt
                    };

                    Some((b, ReadStream { ctxt, mode }))
                } else {
                    None
                }
            }
        }
    }

    /// Equivalent to [`ReadCtxt::read_base`], with unconventional but technically-sound
    /// multi-byte interpretation in bits-mode.
    pub fn read_base(
        self,
        kind: BaseKind<Endian>,
    ) -> Result<(Value, Self), crate::error::BufferLimitError> {
        let ReadStream { ctxt, mode } = self;
        let pos = ctxt.offset;
        match mode {
            BinaryMode::Bytes => {
                let (v, ret) = ctxt.read_base(kind)?;
                Ok((v, Self { ctxt: ret, mode }))
            }
            BinaryMode::Bits { .. } => match kind {
                BaseKind::U8 => {
                    let Some((b, this)) = self.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos));
                    };
                    Ok((Value::U8(b), this))
                }
                BaseKind::I8 => {
                    let Some((b, this)) = self.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos));
                    };
                    Ok((Value::numeric_const(b as i8), this))
                }
                BaseKind::U16Ext(endian) => {
                    let this = self;
                    let Some((b0, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos));
                    };
                    let Some((b1, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 1));
                    };
                    let v = Value::U16(match endian {
                        Endian::Be => u16::from_be_bytes([b0, b1]),
                        Endian::Le => u16::from_le_bytes([b0, b1]),
                    });
                    Ok((v, this))
                }
                BaseKind::I16Ext(endian) => {
                    let this = self;
                    let Some((b0, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos));
                    };
                    let Some((b1, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 1));
                    };
                    let v = Value::numeric_const(match endian {
                        Endian::Be => u16::from_be_bytes([b0, b1]),
                        Endian::Le => u16::from_le_bytes([b0, b1]),
                    } as i16);
                    Ok((v, this))
                }
                BaseKind::U32Ext(endian) => {
                    let this = self;
                    let Some((b0, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos));
                    };
                    let Some((b1, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 1));
                    };
                    let Some((b2, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 2));
                    };
                    let Some((b3, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 3));
                    };

                    let v = Value::U32(match endian {
                        Endian::Be => u32::from_be_bytes([b0, b1, b2, b3]),
                        Endian::Le => u32::from_le_bytes([b0, b1, b2, b3]),
                    });
                    Ok((v, this))
                }
                BaseKind::I32Ext(endian) => {
                    let this = self;
                    let Some((b0, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos));
                    };
                    let Some((b1, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 1));
                    };
                    let Some((b2, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 2));
                    };
                    let Some((b3, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 3));
                    };

                    let v = Value::numeric_const(match endian {
                        Endian::Be => u32::from_be_bytes([b0, b1, b2, b3]),
                        Endian::Le => u32::from_le_bytes([b0, b1, b2, b3]),
                    } as i32);
                    Ok((v, this))
                }
                BaseKind::U64Ext(endian) => {
                    let this = self;
                    let Some((b0, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos));
                    };
                    let Some((b1, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 1));
                    };
                    let Some((b2, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 2));
                    };
                    let Some((b3, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 3));
                    };
                    let Some((b4, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 4));
                    };
                    let Some((b5, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 5));
                    };
                    let Some((b6, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 6));
                    };
                    let Some((b7, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 7));
                    };

                    let v = Value::U64(match endian {
                        Endian::Be => u64::from_be_bytes([b0, b1, b2, b3, b4, b5, b6, b7]),
                        Endian::Le => u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7]),
                    });
                    Ok((v, this))
                }
                BaseKind::I64Ext(endian) => {
                    let this = self;
                    let Some((b0, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos));
                    };
                    let Some((b1, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 1));
                    };
                    let Some((b2, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 2));
                    };
                    let Some((b3, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 3));
                    };
                    let Some((b4, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 4));
                    };
                    let Some((b5, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 5));
                    };
                    let Some((b6, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 6));
                    };
                    let Some((b7, this)) = this.read_byte() else {
                        return Err(ctxt.kind.overbyte(pos + 7));
                    };

                    let v = Value::numeric_const(match endian {
                        Endian::Be => u64::from_be_bytes([b0, b1, b2, b3, b4, b5, b6, b7]),
                        Endian::Le => u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7]),
                    } as i64);
                    Ok((v, this))
                }
            },
        }
    }

    /// Splits `self` at the given position relative to the current offset,
    /// returning a tuple of two `ReadStream` instances if the split is valid.
    ///
    /// Behaves as [`ReadCtxt::split_at`] for byte-mode streams.
    ///
    /// For bits-mode streams, follows the same unit-scaled logic, with the split occuring `n`
    /// bit-positions ahead of the cursor. The first half's input is cut to the bytes covering its
    /// last bit, with `trim` recording how much of the final byte lies past the split; the second
    /// half keeps the original input and bound.
    pub fn split_at(self, n: usize) -> Option<(Self, Self)> {
        let ReadStream { ctxt, mode } = self;
        match mode {
            BinaryMode::Bytes => {
                let (ctxt0, ctxt1) = ctxt.split_at(n)?;
                Some((Self { ctxt: ctxt0, mode }, Self { ctxt: ctxt1, mode }))
            }
            BinaryMode::Bits { .. } => {
                let mid = ctxt.offset.checked_add(n)?;
                if mid <= self.len() {
                    let mid_bytes = mid.div_ceil(8);
                    let fst = Self {
                        ctxt: ReadCtxt {
                            input: &ctxt.input[..mid_bytes],
                            ..ctxt
                        },
                        mode: BinaryMode::Bits {
                            // always in `0..8`, since `mid_bytes` is `mid` rounded up to a byte
                            trim: Trim::from_low_bits(mid_bytes * 8 - mid),
                        },
                    };
                    let snd = Self {
                        ctxt: ReadCtxt {
                            offset: mid,
                            ..ctxt
                        },
                        mode,
                    };
                    Some((fst, snd))
                } else {
                    None
                }
            }
        }
    }

    /// Creates a new `ReadStream` with the same buffer-data as `self`, but with an offset of `n`.
    ///
    /// The new `ReadStream` is only created if `n` is a valid offset into the input slice.
    pub fn seek_to(self, n: usize) -> Option<Self> {
        let ReadStream { ctxt, mode } = self;
        match mode {
            BinaryMode::Bytes => Some(Self {
                ctxt: ctxt.seek_to(n)?,
                mode,
            }),
            BinaryMode::Bits { .. } => {
                if n <= self.len() {
                    let ctxt = ReadCtxt { offset: n, ..ctxt };
                    Some(Self { ctxt, mode })
                } else {
                    None
                }
            }
        }
    }

    pub fn skip_remainder(self) -> Self {
        let ReadStream { ctxt, mode } = self;
        match mode {
            BinaryMode::Bytes => Self {
                ctxt: ctxt.skip_remainder(),
                mode,
            },
            BinaryMode::Bits { .. } => {
                let ctxt = ReadCtxt {
                    offset: self.len(),
                    ..ctxt
                };
                Self { ctxt, mode }
            }
        }
    }

    /// Enters a bit-context, provided that we are not already in one.
    ///
    /// # Panics
    ///
    /// Panics if already in bits-mode.
    ///
    /// # Notes
    ///
    /// While in bits-mode, `ctxt.offset` is overloaded to serve as the bit-cursor
    /// (relative to the byte where bits-mode was entered)
    ///
    /// This is how we compute the offset (`self.offset()`) for:
    ///
    /// * Values returned by `Decoder::Pos` and `Decoder::ReifyView`
    /// * The offsets stored in `View` and certain decode-errors
    /// * How many bytes to advance in the parent, byte-mode view when closing via [`Self::exit_bits`]
    ///
    /// This requires us to reslice the inner `ReadCtxt`, trimming leading bytes up to the value
    /// of `ctxt.offset` before we reset it to `0`.
    ///
    /// The re-sliced input is also capped at `usize::MAX / 8` bytes, so that every bit offset
    /// into it (up to `input.len() * 8`) fits in a `usize`; bits past the cap read as an overrun.
    /// This only matters on targets narrower than 64 bits.
    pub fn enter_bits(self) -> Self {
        let ReadStream { ctxt, mode } = self;
        match mode {
            BinaryMode::Bytes => {
                let rem = ctxt.remaining();
                let ctxt = ReadCtxt {
                    input: &rem[..rem.len().min(MAX_BITS_INPUT)],
                    offset: 0,
                    ..ctxt
                };
                let mode = BinaryMode::Bits { trim: Trim::T0 };
                Self { ctxt, mode }
            }
            BinaryMode::Bits { .. } => {
                panic!("cannot enter bits-mode a second time before escaping it")
            }
        }
    }

    /// Finishes out a bit-stream and appropriately advances the outer byte-stream it was created from
    /// by skipping `n` positions where `n := celing(pos / 8)` (taking the bit cursor `pos` from `inner`).
    ///
    /// Returns an overrun error if `outer` has fewer than `n` bytes remaining.
    pub fn exit_bits(outer: Self, inner: Self) -> Result<Self, BufferLimitError> {
        debug_assert!(matches!(outer.mode, BinaryMode::Bytes));
        match inner.mode {
            BinaryMode::Bytes => panic!("argument `inner` of exit_bits should not be byte-stream"),
            BinaryMode::Bits { .. } => {
                let bytes_read = inner.ctxt.offset.div_ceil(8);
                let (_read, rem) = outer
                    .split_at(bytes_read)
                    .ok_or(outer.kind().overrun(bytes_read, outer.offset()))?;
                Ok(rem)
            }
        }
    }

    /// Captures a snapshot of the buffer at its current position for error-reporting
    /// purposes.
    ///
    /// If `limit` is provided, up to that many bytes will be shown.
    ///
    /// In bits-mode, whole bytes are shown instead, starting from the byte that holds the bit at
    /// the cursor (bit `pos % 8` of the first byte, for bit-offset `pos`), so the snapshot lines up
    /// with the offset in either mode. Once no bits remain the snapshot is empty, even if the
    /// stream was split partway through its last byte.
    pub fn snapshot_buffer(self, limit: Option<usize>) -> Vec<u8> {
        let ReadStream { ctxt, mode } = self;
        let slice = match mode {
            BinaryMode::Bytes => ctxt.remaining(),
            // a mid-byte split keeps the byte holding the split, so the cursor can sit inside it
            // with none of its bits left to read
            BinaryMode::Bits { .. } if self.remaining_len() == 0 => &[],
            // `pos <= input.len() * 8`, so this is in bounds
            BinaryMode::Bits { .. } => &ctxt.input[ctxt.offset / 8..],
        };
        let len = slice.len();
        let n = limit.map_or(len, |n| len.min(n));
        slice[..n].to_owned()
    }

    /// Remaining length of the buffer, i.e. how many successive [`ReadStream::read_byte`] calls
    /// will succeed before they start failing.
    pub const fn remaining_len(self) -> usize {
        let ReadStream { ctxt, mode } = self;
        match mode {
            BinaryMode::Bytes => ctxt.input.len() - ctxt.offset,
            BinaryMode::Bits { trim } => ctxt.input.len() * 8 - trim as usize - ctxt.offset,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads every remaining bit of `s` (bits-mode), returning them in order with the final stream.
    fn drain_bits(mut s: ReadStream<'_>) -> (Vec<u8>, ReadStream<'_>) {
        let mut out = Vec::new();
        while let Some((b, rest)) = s.read_byte() {
            out.push(b);
            s = rest;
        }
        (out, s)
    }

    #[test]
    fn bits_mode_split_mid_byte() {
        // byte 0 = 0b1010_0101 reads LSB-first as 1,0,1,0,0,1,0,1
        let input = [0xAAu8, 0b1010_0101, 0b0000_0011, 0xBB];
        let outer = ReadStream::from_value(&input).seek_to(1).unwrap();
        let bits = outer.enter_bits();
        assert_eq!(bits.offset(), 0);
        assert_eq!(bits.len(), 24);
        assert_eq!(bits.remaining_len(), 24);

        // advance 2 bits, then split 9 bits ahead: ends at bit 11, partway through byte 1
        let (_, bits) = bits.split_at(2).unwrap();
        let (fst, snd) = bits.split_at(9).unwrap();
        assert_eq!((fst.offset(), fst.len(), fst.remaining_len()), (2, 11, 9));
        assert_eq!((snd.offset(), snd.len(), snd.remaining_len()), (11, 24, 13));
        assert!(bits.split_at(23).is_none());

        let (fst_bits, fst_end) = drain_bits(fst);
        assert_eq!(fst_bits, [1, 0, 0, 1, 0, 1, 1, 1, 0]);
        assert_eq!(fst_end.offset(), 11);
        let (snd_bits, _) = drain_bits(snd);
        // rest of byte 1 (0b0000_0011, bits 3..8), then all of 0xBB LSB-first
        assert_eq!(snd_bits, [0, 0, 0, 0, 0, 1, 1, 0, 1, 1, 1, 0, 1]);

        // seeking stays within the (trimmed) bound
        assert_eq!(fst.seek_to(11).unwrap().offset(), 11);
        assert!(fst.seek_to(12).is_none());
        assert_eq!(fst.skip_remainder().offset(), 11);

        // leaving bits-mode after 11 bits advances the outer stream by 2 bytes
        let after = ReadStream::exit_bits(outer, fst_end).unwrap();
        assert_eq!(after.offset(), 3);
        assert_eq!(after.read_byte().unwrap().0, 0xBB);
    }

    /// Leaving bits-mode with a bit cursor past the outer stream's remaining bytes is an overrun
    /// error rather than a panic.
    #[test]
    fn exit_bits_overrun_is_error() {
        let input = [0u8; 4];
        let outer = ReadStream::from_value(&input);
        let (_, bits) = outer.enter_bits().split_at(17).unwrap();
        // 17 bits needs 3 bytes; an outer stream with only 2 left cannot advance that far
        let short = outer.seek_to(2).unwrap();
        assert!(ReadStream::exit_bits(short, bits).is_err());
        assert_eq!(ReadStream::exit_bits(outer, bits).unwrap().offset(), 3);
    }

    /// In either mode the snapshot starts where the cursor is (in bits-mode, at the byte holding
    /// the cursor's bit) and holds up to `limit` bytes.
    #[test]
    fn snapshot_buffer_starts_at_cursor() {
        let input: Vec<u8> = (0..100).collect();
        let bytes = ReadStream::from_value(&input).seek_to(75).unwrap();
        assert_eq!(bytes.snapshot_buffer(Some(4)), [75, 76, 77, 78]);

        let bits = ReadStream::from_value(&input)
            .seek_to(10)
            .unwrap()
            .enter_bits();
        // bit 523 since entering bits-mode is bit 3 of byte 10 + 65 = 75
        let bits = bits.seek_to(523).unwrap();
        assert_eq!(bits.snapshot_buffer(Some(4)), [75, 76, 77, 78]);
        // short of `limit` at the end of the stream, and empty once all bits are read
        assert_eq!(bits.seek_to(712).unwrap().snapshot_buffer(Some(4)), [99]);
        assert_eq!(
            bits.seek_to(720).unwrap().snapshot_buffer(Some(4)),
            [] as [u8; 0]
        );

        // split partway through byte 76: the stream keeps that byte but trims its last 5 bits,
        // so once its 3 kept bits are read there is nothing left to show
        let (fst, _) = bits.split_at(8).unwrap();
        assert_eq!(fst.snapshot_buffer(Some(4)), [75, 76]);
        let end = fst.seek_to(531).unwrap();
        assert_eq!(end.remaining_len(), 0);
        assert_eq!(end.snapshot_buffer(Some(4)), [] as [u8; 0]);
    }

    /// A split so far ahead that `offset + n` overflows (e.g. a `Slice` length of `u64::MAX` read
    /// from the input) is out of bounds, in either mode, rather than wrapping around.
    #[test]
    fn split_at_overflowing_length_is_out_of_bounds() {
        let input = [0u8; 4];
        let bytes = ReadStream::from_value(&input).seek_to(1).unwrap();
        assert!(bytes.split_at(usize::MAX).is_none());
        let bits = bytes.enter_bits().seek_to(3).unwrap();
        assert!(bits.split_at(usize::MAX).is_none());
    }

    #[test]
    fn trim_from_low_bits() {
        for n in 0..32usize {
            assert_eq!(Trim::from_low_bits(n) as usize, n % 8);
        }
    }

    #[test]
    fn read_stream_size() {
        // `Trim`'s unused byte values hold `BinaryMode::Bytes`, so the mode needs no separate tag.
        assert_eq!(std::mem::size_of::<BinaryMode>(), 1);
        // `BinaryMode` must stay small enough not to grow `ReadStream` past one word over `ReadCtxt`.
        assert_eq!(
            std::mem::size_of::<ReadStream<'_>>(),
            std::mem::size_of::<ReadCtxt<'_>>() + std::mem::size_of::<usize>()
        );
    }
}
