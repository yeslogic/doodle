use serde::Serialize;

use crate::{BaseKind, Endian, decoder::Value};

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
    /// exceeds the length of the input.
    pub fn split_at(&self, n: usize) -> Option<(ReadCtxt<'a>, ReadCtxt<'a>)> {
        if self.offset + n <= self.input.len() {
            let fst = ReadCtxt {
                input: &self.input[..self.offset + n],
                ..*self
            };
            let snd = ReadCtxt {
                offset: self.offset + n,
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

/// Wrapper around `ReadCtxt<'a>` that stores extra `Decoder`-specific metadata
/// to avoid duplicating buffers for specialized parses.
#[derive(Debug, Clone, Copy)]
pub struct ReadStream<'a> {
    /// Internal `ctxt` we are operating on
    ctxt: ReadCtxt<'a>,
    /// Control-flag that allows for on-the-fly bits-mode switching without buffer duplication.
    mode: BinaryMode,
}

#[derive(Debug, Clone, Copy, Default)]
enum BinaryMode {
    #[default]
    Bytes,
    Bits {
        /// bit-level cursor (relative to `ctxt.remaining()`)
        pos: usize,
        /// upper-bound for `pos` (relative to `ctxt.remaining()`)
        end: usize,
    },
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
    /// For bits-mode, this will be the number of bit-positions advanced since we entered Bits-mode (`pos`).
    pub fn offset(&self) -> usize {
        match self.mode {
            BinaryMode::Bytes => self.ctxt.offset,
            BinaryMode::Bits { pos, .. } => pos,
        }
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
    /// advance [`offset`] to.
    ///
    /// For byte-mode, this will be the overall length of [`ReadCtxt::input`]
    ///
    /// For bits-mode, this will be the recorded max-bit-offset at time of creation (`end`).
    pub fn len(&self) -> usize {
        match self.mode {
            BinaryMode::Bytes => self.ctxt.input.len(),
            BinaryMode::Bits { end, .. } => end,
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
            BinaryMode::Bits { pos, end } => {
                if pos < end {
                    // how many bytes we add to offset to get the correct index
                    let q = pos / 8;
                    // which bit we select from the byte in question
                    let r = pos % 8;

                    // index into `input` of the byte we are reading within
                    let ix = ctxt.offset + q;

                    let b = (ctxt.input[ix] & (1 << r)) >> r;
                    let new_mode = BinaryMode::Bits { pos: pos + 1, end };

                    Some((
                        b,
                        ReadStream {
                            ctxt,
                            mode: new_mode,
                        },
                    ))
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
        match mode {
            BinaryMode::Bytes => {
                let (v, ret) = ctxt.read_base(kind)?;
                Ok((v, Self { ctxt: ret, mode }))
            }
            BinaryMode::Bits { pos, .. } => match kind {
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
    /// For bits-mode streams, uses mode-internal fields to virtually bisect `self` following
    /// the same unit-scaled logic, with the split occuring `n` bit-positiions ahead of
    /// `pos`. The underlying `ReadCtxt`s held by each half will be unaltered.
    pub fn split_at(self, n: usize) -> Option<(Self, Self)> {
        let ReadStream { ctxt, mode } = self;
        match mode {
            BinaryMode::Bytes => {
                let (ctxt0, ctxt1) = ctxt.split_at(n)?;
                Some((Self { ctxt: ctxt0, mode }, Self { ctxt: ctxt1, mode }))
            }
            BinaryMode::Bits { pos, end } => {
                if pos + n <= end {
                    let mode0 = BinaryMode::Bits { pos, end: pos + n };
                    let mode1 = BinaryMode::Bits { pos: pos + n, end };
                    Some((Self { ctxt, mode: mode0 }, Self { ctxt, mode: mode1 }))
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
            BinaryMode::Bits { end, .. } => {
                if n <= end {
                    let mode = BinaryMode::Bits { pos: n, end };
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
            BinaryMode::Bits { end, .. } => {
                let mode = BinaryMode::Bits { pos: end, end };
                Self { ctxt, mode }
            }
        }
    }

    /// Enters a bit-context, provided that we are not already in one.
    ///
    /// # Panics
    ///
    /// Panics if already in bits-mode.
    pub fn enter_bits(self) -> Self {
        let ReadStream { ctxt, mode } = self;
        match mode {
            BinaryMode::Bytes => {
                let mode = BinaryMode::Bits {
                    pos: 0,
                    end: ctxt.remaining().len() * 8,
                };
                Self { ctxt, mode }
            }
            BinaryMode::Bits { .. } => {
                panic!("cannot enter bits-mode a second time before escaping it")
            }
        }
    }

    /// Finishes out a bit-stream and appropriately advances the outer byte-stream it was created from
    /// by skipping `n` positions where `n := celing(pos / 8)` (taking `pos` from `inner`).
    pub fn exit_bits(outer: Self, inner: Self) -> Self {
        debug_assert!(matches!(outer.mode, BinaryMode::Bytes));
        match inner.mode {
            BinaryMode::Bytes => panic!("argument `inner` of exit_bits should not be byte-stream"),
            BinaryMode::Bits { pos, .. } => {
                let bytes_read = pos.div_ceil(8);
                let (_read, rem) = outer
                    .split_at(bytes_read)
                    .expect("bad split_at in exit_bits");
                rem
            }
        }
    }

    /// Captures a snapshot of the buffer at its current position for error-reporting
    /// purposes.
    ///
    /// If `limit` is provided, up to that many bytes will be shown.
    ///
    /// In bits-mode, whole-bytes are shown instead, either to `end` or to `pos + limit`
    /// (as number of bits to show).
    pub fn snapshot_buffer(self, limit: Option<usize>) -> Vec<u8> {
        let ReadStream { ctxt, mode } = self;
        match mode {
            BinaryMode::Bytes => {
                let slice = ctxt.remaining();
                let len = slice.len();
                let n = limit.map_or(len, |n| len.min(n));
                slice[..n].to_owned()
            }
            BinaryMode::Bits { pos, .. } => {
                let slice = ctxt.remaining();
                let len = slice.len();
                let n = limit.map_or(len, |n| len.min((n + pos).div_ceil(8)));
                slice[..n].to_owned()
            }
        }
    }

    /// Remaining length of the buffer, i.e. how many successive [`ReadStream::read_byte`] calls
    /// will succeed before they start failing.
    pub const fn remaining_len(self) -> usize {
        let ReadStream { ctxt, mode } = self;
        match mode {
            BinaryMode::Bytes => ctxt.input.len() - ctxt.offset,
            BinaryMode::Bits { pos, end } => end - pos,
        }
    }
}
