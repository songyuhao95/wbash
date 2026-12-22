use crate::files::windows_path;
use encoding_rs::{DecoderResult, Encoder, EncoderResult};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;

#[derive(Clone, Copy)]
enum Encoding {
    Ascii,
    Latin1,
    Utf16,
    Utf16Le,
    Utf16Be,
    Legacy(&'static encoding_rs::Encoding),
}

impl Encoding {
    fn parse(label: &str) -> Result<Self, String> {
        let name = label.to_ascii_lowercase();
        match name.as_str() {
            "ascii" | "us-ascii" | "ansi_x3.4-1968" | "iso646-us" | "c" | "posix" => {
                Ok(Self::Ascii)
            }
            "iso-8859-1" | "iso8859-1" | "iso_8859-1" | "latin1" | "latin-1" | "l1" => {
                Ok(Self::Latin1)
            }
            "utf-16" | "utf16" => Ok(Self::Utf16),
            "utf-16le" | "utf16le" => Ok(Self::Utf16Le),
            "utf-16be" | "utf16be" => Ok(Self::Utf16Be),
            "cp1252" => Ok(Self::Legacy(encoding_rs::WINDOWS_1252)),
            "sjis" => Ok(Self::Legacy(encoding_rs::SHIFT_JIS)),
            _ => match encoding_rs::Encoding::for_label_no_replacement(name.as_bytes()) {
                Some(encoding)
                    if encoding != encoding_rs::UTF_16LE && encoding != encoding_rs::UTF_16BE =>
                {
                    Ok(Self::Legacy(encoding))
                }
                _ => Err(format!("conversion involving '{label}' is not supported")),
            },
        }
    }

    fn source_width(self, text: &str) -> Option<usize> {
        match self {
            Self::Ascii | Self::Latin1 => Some(text.chars().count()),
            Self::Utf16 | Self::Utf16Le | Self::Utf16Be => Some(text.encode_utf16().count() * 2),
            Self::Legacy(encoding) if encoding == encoding_rs::UTF_8 => Some(text.len()),
            Self::Legacy(encoding) if encoding.is_single_byte() => Some(text.chars().count()),
            Self::Legacy(_) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Invalid {
    Stop,
    Drop,
    DropWithDiagnostic,
}

struct Options {
    source: Encoding,
    destination: Encoding,
    invalid: Invalid,
    quiet: bool,
    output: Option<OsString>,
    inputs: Vec<OsString>,
}

pub fn iconv(
    args: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let options = match parse(args, output) {
        Ok(Some(options)) => options,
        Ok(None) => return 0,
        Err(error) => {
            let _ = writeln!(errors, "iconv: {error}");
            return 1;
        }
    };
    let result = if let Some(path) = &options.output {
        let path = windows_path(path);
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        (|| {
            let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
            let result = convert_inputs(&options, input, temporary.as_file_mut(), errors);
            temporary.persist(&path).map_err(|error| error.error)?;
            Ok(result)
        })()
    } else {
        Ok(convert_inputs(&options, input, output, errors))
    };
    result.unwrap_or_else(|error: io::Error| {
        let _ = writeln!(errors, "iconv: {error}");
        1
    })
}

fn parse(args: &[OsString], output: &mut dyn Write) -> Result<Option<Options>, String> {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
    let locale_encoding = locale
        .as_deref()
        .and_then(|value| {
            let value = value.split('@').next()?;
            let label = value.split_once('.').map_or(value, |(_, label)| label);
            Encoding::parse(label).ok()
        })
        .unwrap_or(Encoding::Legacy(encoding_rs::UTF_8));
    let mut source = locale_encoding;
    let mut destination = locale_encoding;
    let mut invalid = Invalid::Stop;
    let mut quiet = false;
    let mut target = None;
    let mut inputs = Vec::new();
    let mut parse_options = true;
    let mut arguments = args.iter();
    while let Some(argument) = arguments.next() {
        let Some(flag) = argument
            .to_str()
            .filter(|flag| parse_options && flag.starts_with('-') && *flag != "-")
        else {
            inputs.push(argument.clone());
            continue;
        };
        if flag == "--" {
            parse_options = false;
            continue;
        }
        if flag == "--help" {
            writeln!(
                output,
                "Usage: iconv [-cs] [-f ENCODING] [-t ENCODING] [-o FILE] [FILE ...]"
            )
            .map_err(|error| error.to_string())?;
            return Ok(None);
        }
        let (flags, attached) = if flag.starts_with("--") {
            let (key, value) = flag
                .split_once('=')
                .map_or((flag, None), |(key, value)| (key, Some(OsStr::new(value))));
            let short = match key {
                "--from-code" => "f",
                "--to-code" => "t",
                "--output" => "o",
                "--list" => "l",
                "--silent" => "s",
                _ => return Err(format!("unrecognized option '{key}'")),
            };
            if value.is_some() && !matches!(short, "f" | "t" | "o") {
                return Err(format!("option '{key}' does not take an argument"));
            }
            (short, value)
        } else {
            (&flag[1..], None)
        };
        for (index, option) in flags.char_indices() {
            match option {
                'c' => invalid = Invalid::Drop,
                's' => quiet = true,
                'l' => {
                    writeln!(output, "ASCII ISO-8859-1 UTF-8 UTF-16 UTF-16LE UTF-16BE WINDOWS-1252 \
                                      GBK GB18030 BIG5 SHIFT_JIS EUC-JP ISO-2022-JP EUC-KR KOI8-R KOI8-U")
                        .map_err(|error| error.to_string())?;
                    return Ok(None);
                }
                'f' | 't' | 'o' => {
                    let rest = &flags[index + 1..];
                    let value = attached
                        .or_else(|| (!rest.is_empty()).then_some(OsStr::new(rest)))
                        .or_else(|| arguments.next().map(OsString::as_os_str))
                        .ok_or_else(|| format!("option '-{option}' requires an argument"))?;
                    if option == 'o' {
                        target = Some(value.to_owned());
                    } else {
                        let label = value.to_str().ok_or("invalid encoding name")?;
                        let label =
                            if option == 't' && label.to_ascii_uppercase().ends_with("//IGNORE") {
                                if invalid == Invalid::Stop {
                                    invalid = Invalid::DropWithDiagnostic;
                                }
                                &label[..label.len() - "//IGNORE".len()]
                            } else {
                                label
                            };
                        let encoding = Encoding::parse(label)?;
                        if option == 'f' {
                            source = encoding
                        } else {
                            destination = encoding
                        };
                    }
                    break;
                }
                _ => return Err(format!("invalid option -- '{option}'")),
            }
        }
    }
    if inputs.is_empty() {
        inputs.push("-".into());
    }
    Ok(Some(Options {
        source,
        destination,
        invalid,
        quiet,
        output: target,
        inputs,
    }))
}

fn convert_inputs(
    options: &Options,
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut output = BufWriter::new(output);
    let mut encoder = Output::new(&mut output, options.destination);
    let mut failed = false;
    for path in &options.inputs {
        let result = if path == "-" {
            convert(input, &mut encoder, options)
        } else {
            File::open(windows_path(path))
                .map_err(|error| format!("{}: {error}", path.to_string_lossy()))
                .and_then(|mut file| convert(&mut file, &mut encoder, options))
        };
        if let Err(error) = result {
            if !options.quiet {
                let _ = writeln!(errors, "iconv: {error}");
            }
            failed = true;
            break;
        }
    }
    let finished = encoder.finish().and_then(|()| output.flush());
    if let Err(error) = finished {
        if !options.quiet && error.kind() != io::ErrorKind::BrokenPipe {
            let _ = writeln!(errors, "iconv: {error}");
        }
        failed = true;
    }
    i32::from(failed)
}

fn convert(input: &mut dyn Read, output: &mut Output<'_>, options: &Options) -> Result<(), String> {
    let mut input = BufReader::new(input);
    let encoding = match options.source {
        Encoding::Utf16 => {
            let mut prefix = Vec::with_capacity(2);
            input
                .by_ref()
                .take(2)
                .read_to_end(&mut prefix)
                .map_err(|error| error.to_string())?;
            let (encoding, bom) = match prefix.as_slice() {
                [0xfe, 0xff] => (encoding_rs::UTF_16BE, true),
                [0xff, 0xfe] => (encoding_rs::UTF_16LE, true),
                _ => (encoding_rs::UTF_16LE, false),
            };
            let decoder = encoding.new_decoder_without_bom_handling();
            if bom {
                return decode_stream(&mut input, decoder, output, options, 2);
            } else {
                return decode_stream(
                    &mut io::Cursor::new(prefix).chain(input),
                    decoder,
                    output,
                    options,
                    0,
                );
            }
        }
        Encoding::Utf16Le => Some(encoding_rs::UTF_16LE),
        Encoding::Utf16Be => Some(encoding_rs::UTF_16BE),
        Encoding::Legacy(encoding) => Some(encoding),
        Encoding::Ascii | Encoding::Latin1 => None,
    };
    if let Some(encoding) = encoding {
        return decode_stream(
            &mut input,
            encoding.new_decoder_without_bom_handling(),
            output,
            options,
            0,
        );
    }
    let mut offset = 0;
    let mut skipped = false;
    let mut text = String::with_capacity(8192);
    let ascii = matches!(options.source, Encoding::Ascii);
    loop {
        let bytes = input.fill_buf().map_err(|error| error.to_string())?;
        if bytes.is_empty() {
            break;
        }
        let width = if ascii {
            bytes
                .iter()
                .position(|byte| !byte.is_ascii())
                .unwrap_or(bytes.len())
        } else {
            bytes.len()
        };
        text.clear();
        text.extend(bytes[..width].iter().copied().map(char::from));
        write_text(output, &text, options, offset, &mut skipped)?;
        let mut consumed = width;
        if width < bytes.len() {
            if options.invalid == Invalid::Stop {
                return Err(illegal(offset + consumed));
            }
            consumed += 1;
            skipped = true;
        }
        input.consume(consumed);
        offset += consumed;
    }
    report_dropped(options, skipped, offset)
}

fn decode_stream(
    input: &mut impl BufRead,
    mut decoder: encoding_rs::Decoder,
    output: &mut Output<'_>,
    options: &Options,
    mut offset: usize,
) -> Result<(), String> {
    let mut skipped = false;
    let mut text = String::with_capacity(8192);
    let mut text_start = offset;
    loop {
        let bytes = input.fill_buf().map_err(|error| error.to_string())?;
        let last = bytes.is_empty();
        let (result, consumed) =
            decoder.decode_to_string_without_replacement(bytes, &mut text, last);
        offset += consumed;
        write_text(output, &text, options, text_start, &mut skipped)?;
        text_start += options.source.source_width(&text).unwrap_or(0);
        text.clear();
        input.consume(consumed);
        match result {
            DecoderResult::InputEmpty if last => break,
            DecoderResult::InputEmpty | DecoderResult::OutputFull => {}
            DecoderResult::Malformed(_, _) if last => {
                return Err("incomplete character or shift sequence at end of buffer".into());
            }
            DecoderResult::Malformed(length, after) => {
                let start = offset - usize::from(length) - usize::from(after);
                if options.invalid == Invalid::Stop {
                    return Err(illegal(start));
                }
                text_start = start + usize::from(length);
                skipped = true;
            }
        }
    }
    report_dropped(options, skipped, offset)
}

fn report_dropped(options: &Options, skipped: bool, offset: usize) -> Result<(), String> {
    if skipped && options.invalid == Invalid::DropWithDiagnostic {
        Err(illegal(offset))
    } else {
        Ok(())
    }
}

fn write_text(
    output: &mut Output<'_>,
    mut text: &str,
    options: &Options,
    mut offset: usize,
    skipped: &mut bool,
) -> Result<(), String> {
    while let Some((prefix, character)) = output.write(text).map_err(|error| error.to_string())? {
        if options.invalid == Invalid::Stop {
            return Err(options.source.source_width(&text[..prefix]).map_or_else(
                || "illegal input sequence".into(),
                |width| illegal(offset + width),
            ));
        }
        *skipped = true;
        let consumed = prefix + character.len_utf8();
        offset += options.source.source_width(&text[..consumed]).unwrap_or(0);
        text = &text[consumed..];
    }
    Ok(())
}

fn illegal(offset: usize) -> String {
    format!("illegal input sequence at position {offset}")
}

struct Output<'a> {
    writer: &'a mut dyn Write,
    encoding: Encoding,
    encoder: Option<Encoder>,
    started: bool,
    buffer: Vec<u8>,
}

impl<'a> Output<'a> {
    fn new(writer: &'a mut dyn Write, encoding: Encoding) -> Self {
        let encoder = match encoding {
            Encoding::Legacy(encoding) if encoding != encoding_rs::UTF_8 => {
                Some(encoding.new_encoder())
            }
            _ => None,
        };
        Self {
            writer,
            encoding,
            encoder,
            started: false,
            buffer: Vec::with_capacity(8192),
        }
    }

    fn write(&mut self, text: &str) -> io::Result<Option<(usize, char)>> {
        if text.is_empty() {
            return Ok(None);
        }
        self.buffer.clear();
        match self.encoding {
            Encoding::Ascii | Encoding::Latin1 => {
                let max = if matches!(self.encoding, Encoding::Ascii) {
                    127
                } else {
                    255
                };
                for (index, character) in text.char_indices() {
                    if u32::from(character) > max {
                        self.writer.write_all(&self.buffer)?;
                        return Ok(Some((index, character)));
                    }
                    self.buffer.push(character as u8);
                }
            }
            Encoding::Utf16 | Encoding::Utf16Le | Encoding::Utf16Be => {
                if !self.started && matches!(self.encoding, Encoding::Utf16) {
                    self.buffer.extend_from_slice(b"\xff\xfe");
                }
                self.started = true;
                for unit in text.encode_utf16() {
                    let bytes = if matches!(self.encoding, Encoding::Utf16Be) {
                        unit.to_be_bytes()
                    } else {
                        unit.to_le_bytes()
                    };
                    self.buffer.extend_from_slice(&bytes);
                }
            }
            Encoding::Legacy(_) => {
                let Some(encoder) = &mut self.encoder else {
                    return self.writer.write_all(text.as_bytes()).map(|()| None);
                };
                let mut offset = 0;
                loop {
                    self.buffer.clear();
                    let (result, consumed) = encoder.encode_from_utf8_to_vec_without_replacement(
                        &text[offset..],
                        &mut self.buffer,
                        false,
                    );
                    self.writer.write_all(&self.buffer)?;
                    offset += consumed;
                    match result {
                        EncoderResult::InputEmpty => return Ok(None),
                        EncoderResult::OutputFull => {}
                        EncoderResult::Unmappable(character) => {
                            return Ok(Some((offset - character.len_utf8(), character)));
                        }
                    }
                }
            }
        }
        self.writer.write_all(&self.buffer)?;
        Ok(None)
    }

    fn finish(&mut self) -> io::Result<()> {
        if let Some(encoder) = &mut self.encoder {
            self.buffer.clear();
            let (result, _) =
                encoder.encode_from_utf8_to_vec_without_replacement("", &mut self.buffer, true);
            if result != EncoderResult::InputEmpty {
                return Err(io::Error::other("cannot finish output encoding"));
            }
            self.writer.write_all(&self.buffer)?;
        }
        Ok(())
    }
}
