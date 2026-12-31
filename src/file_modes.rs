pub fn parse(text: &str, mut mode: u32, is_directory: bool) -> Option<u32> {
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        return u32::from_str_radix(text, 8)
            .ok()
            .filter(|&bits| bits <= 0o7777);
    }
    for clause in text.split(',') {
        let split = clause.find(['+', '-', '='])?;
        let (who, mut actions) = clause.split_at(split);
        let selected = if who.is_empty() {
            0o777
        } else {
            who.bytes().try_fold(0, |mask, target| {
                Some(
                    mask | match target {
                        b'u' => 0o700,
                        b'g' => 0o070,
                        b'o' => 0o007,
                        b'a' => 0o777,
                        _ => return None,
                    },
                )
            })?
        };
        let mut special = 0;
        if selected & 0o700 != 0 {
            special |= 0o4000;
        }
        if selected & 0o070 != 0 {
            special |= 0o2000;
        }
        if selected & 0o007 != 0 {
            special |= 0o1000;
        }
        while let Some((&operation, _)) = actions.as_bytes().split_first() {
            let rest = &actions[1..];
            let end = rest.find(['+', '-', '=']).unwrap_or(rest.len());
            let symbols = &rest[..end];
            actions = &rest[end..];
            let allowed = selected | special;
            let bits = match symbols {
                "u" => ((mode >> 6) & 7) * 0o111,
                "g" => ((mode >> 3) & 7) * 0o111,
                "o" => (mode & 7) * 0o111,
                _ => symbols.bytes().try_fold(0, |bits, symbol| {
                    Some(
                        bits | match symbol {
                            b'r' => 0o444,
                            b'w' => 0o222,
                            b'x' => 0o111,
                            b'X' if is_directory || mode & 0o111 != 0 => 0o111,
                            b'X' => 0,
                            b's' => 0o6000,
                            b't' => 0o1000,
                            _ => return None,
                        },
                    )
                })?,
            } & allowed;
            mode = match operation {
                b'+' => mode | bits,
                b'-' => mode & !bits,
                b'=' => (mode & !allowed) | bits,
                _ => return None,
            };
        }
    }
    Some(mode)
}

pub(crate) fn unix_permissions(mode: u32) -> String {
    let mut permissions = String::new();
    permissions.push(match mode & 0o170000 {
        0o040000 => 'd',
        0o100000 => '-',
        0o120000 => 'l',
        0o010000 => 'p',
        0o020000 => 'c',
        0o060000 => 'b',
        0o140000 => 's',
        _ => '?',
    });
    for (group, (special, uppercase)) in
        [('s', 'S'), ('s', 'S'), ('t', 'T')].into_iter().enumerate()
    {
        let bits = (mode >> (6 - group * 3)) & 7;
        permissions.push(if bits & 4 != 0 { 'r' } else { '-' });
        permissions.push(if bits & 2 != 0 { 'w' } else { '-' });
        permissions.push(match (bits & 1 != 0, mode & (0o4000 >> group) != 0) {
            (true, true) => special,
            (false, true) => uppercase,
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    permissions
}
