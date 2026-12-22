use std::io::{self, Read, Write};

use super::invalid;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Format {
    #[default]
    Binary,
    BigEndian,
    Odc,
    Newc,
    Crc,
}

impl Format {
    pub fn parse(name: &str) -> Result<Self, String> {
        match name {
            "bin" => Ok(Self::Binary),
            "odc" => Ok(Self::Odc),
            "newc" => Ok(Self::Newc),
            "crc" => Ok(Self::Crc),
            _ => Err(format!("unsupported archive format '{name}'")),
        }
    }

    fn alignment(self) -> usize {
        match self {
            Self::Odc => 1,
            Self::Binary | Self::BigEndian => 2,
            Self::Newc | Self::Crc => 4,
        }
    }

    fn header_size(self) -> usize {
        match self {
            Self::Binary | Self::BigEndian => 26,
            Self::Odc => 76,
            Self::Newc | Self::Crc => 110,
        }
    }

    pub fn pad_data(self, size: u64) -> usize {
        padding(self.alignment(), (size % self.alignment() as u64) as usize)
    }

    fn pad_name(self, length: usize) -> usize {
        padding(self.alignment(), self.header_size() + length)
    }
}

pub(super) const TRAILER: &str = "TRAILER!!!";

#[derive(Default)]
pub(super) struct Header {
    pub format: Format,
    pub inode: u32,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub links: u32,
    pub modified: u64,
    pub size: u64,
    pub device: (u32, u32),
    pub checksum: u32,
    pub name: String,
}

impl Header {
    pub fn read(input: &mut dyn Read) -> io::Result<Self> {
        let mut magic = [0; 2];
        input.read_exact(&mut magic)?;
        let format = match magic {
            [0xc7, 0x71] => Format::Binary,
            [0x71, 0xc7] => Format::BigEndian,
            [b'0', b'7'] => {
                let mut suffix = [0; 4];
                input.read_exact(&mut suffix)?;
                match &suffix {
                    b"0707" => Format::Odc,
                    b"0701" => Format::Newc,
                    b"0702" => Format::Crc,
                    _ => return Err(invalid("unrecognized archive format")),
                }
            }
            _ => return Err(invalid("unrecognized archive format")),
        };
        let mut header = Self {
            format,
            ..Self::default()
        };
        let length = match format {
            Format::Binary | Format::BigEndian => {
                let mut data = [0; 24];
                input.read_exact(&mut data)?;
                let mut words = data.as_chunks::<2>().0.iter().map(|&bytes| {
                    u32::from(if format == Format::Binary {
                        u16::from_le_bytes(bytes)
                    } else {
                        u16::from_be_bytes(bytes)
                    })
                });
                header.device.1 = words.next().unwrap();
                header.inode = words.next().unwrap();
                header.mode = words.next().unwrap();
                header.uid = words.next().unwrap();
                header.gid = words.next().unwrap();
                header.links = words.next().unwrap();
                words.next();
                header.modified = u64::from(words.next().unwrap() << 16 | words.next().unwrap());
                let length = words.next().unwrap() as usize;
                header.size = u64::from(words.next().unwrap() << 16 | words.next().unwrap());
                length
            }
            Format::Odc => {
                let mut data = [0; 70];
                input.read_exact(&mut data)?;
                header.device.1 = number(&data[..6], 8)? as u32;
                header.inode = number(&data[6..12], 8)? as u32;
                header.mode = number(&data[12..18], 8)? as u32;
                header.uid = number(&data[18..24], 8)? as u32;
                header.gid = number(&data[24..30], 8)? as u32;
                header.links = number(&data[30..36], 8)? as u32;
                header.modified = number(&data[42..53], 8)?;
                header.size = number(&data[59..70], 8)?;
                number(&data[53..59], 8)? as usize
            }
            Format::Newc | Format::Crc => {
                let mut data = [0; 104];
                input.read_exact(&mut data)?;
                let mut fields = [0_u32; 13];
                for (destination, bytes) in fields.iter_mut().zip(data.as_chunks::<8>().0) {
                    *destination = number(bytes, 16)? as u32;
                }
                let [
                    inode,
                    mode,
                    uid,
                    gid,
                    links,
                    modified,
                    size,
                    major,
                    minor,
                    _,
                    _,
                    length,
                    checksum,
                ] = fields;
                header.inode = inode;
                header.mode = mode;
                header.uid = uid;
                header.gid = gid;
                header.links = links;
                header.modified = u64::from(modified);
                header.size = u64::from(size);
                header.device = (major, minor);
                header.checksum = checksum;
                length as usize
            }
        };
        if length == 0 || length > 131_072 {
            return Err(invalid("invalid archive name length"));
        }
        let mut name = vec![0; length];
        input.read_exact(&mut name)?;
        if name.pop() != Some(0) || name.contains(&0) {
            return Err(invalid("invalid archive file name"));
        }
        header.name =
            String::from_utf8(name).map_err(|_| invalid("archive file name is not UTF-8"))?;
        input.read_exact(&mut [0; 3][..format.pad_name(length)])?;
        Ok(header)
    }

    pub fn write(&self, output: &mut dyn Write) -> io::Result<()> {
        let length = self.name.len() + 1;
        match self.format {
            Format::Binary | Format::BigEndian => {
                let modified = u32::try_from(self.modified)
                    .map_err(|_| invalid("timestamp does not fit binary format"))?;
                let size = u32::try_from(self.size)
                    .map_err(|_| invalid("file size does not fit binary format"))?;
                let fields = [
                    0x71c7,
                    self.device.1,
                    self.inode,
                    self.mode,
                    self.uid,
                    self.gid,
                    self.links,
                    0,
                    modified >> 16,
                    modified & 0xffff,
                    length as u32,
                    size >> 16,
                    size & 0xffff,
                ];
                for field in fields {
                    let field = u16::try_from(field)
                        .map_err(|_| invalid("header value does not fit binary format"))?;
                    output.write_all(&field.to_le_bytes())?;
                }
            }
            Format::Odc => {
                output.write_all(b"070707")?;
                for field in [
                    self.device.1,
                    self.inode,
                    self.mode,
                    self.uid,
                    self.gid,
                    self.links,
                    0,
                ] {
                    write_octal(output, u64::from(field), 6)?;
                }
                write_octal(output, self.modified, 11)?;
                write_octal(output, length as u64, 6)?;
                write_octal(output, self.size, 11)?;
            }
            Format::Newc | Format::Crc => {
                let magic = if self.format == Format::Newc {
                    b"070701"
                } else {
                    b"070702"
                };
                output.write_all(magic)?;
                let fields = [
                    u64::from(self.inode),
                    u64::from(self.mode),
                    u64::from(self.uid),
                    u64::from(self.gid),
                    u64::from(self.links),
                    self.modified,
                    self.size,
                    u64::from(self.device.0),
                    u64::from(self.device.1),
                    0,
                    0,
                    length as u64,
                    u64::from(self.checksum),
                ];
                for field in fields {
                    let field = u32::try_from(field)
                        .map_err(|_| invalid("header value does not fit newc format"))?;
                    write!(output, "{field:08x}")?;
                }
            }
        }
        output.write_all(self.name.as_bytes())?;
        output.write_all(&[0; 4][..1 + self.format.pad_name(length)])
    }

    pub fn hardlink_key(&self) -> Option<(u32, u32, u32)> {
        (self.links > 1 && self.mode & 0o170000 == 0o100000).then_some((
            self.device.0,
            self.device.1,
            self.inode,
        ))
    }
}

pub(super) fn padding(alignment: usize, offset: usize) -> usize {
    (alignment - offset % alignment) % alignment
}

fn number(field: &[u8], radix: u32) -> io::Result<u64> {
    std::str::from_utf8(field)
        .ok()
        .and_then(|field| u64::from_str_radix(field, radix).ok())
        .ok_or_else(|| invalid("invalid numeric archive header field"))
}

fn write_octal(output: &mut dyn Write, value: u64, width: usize) -> io::Result<()> {
    if value >= (1_u64 << (width * 3)) {
        return Err(invalid("header value does not fit odc format"));
    }
    write!(output, "{value:0width$o}")
}
