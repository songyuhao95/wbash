use std::io::{self, Write};

fn guide(name: &str) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    include_str!("help_zh.txt").lines().find_map(|line| {
        let mut fields = line.split('\t');
        let names = fields.next()?;
        if !names.split_whitespace().any(|candidate| candidate == name) {
            return None;
        }
        Some((
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        ))
    })
}

pub fn contains(name: &str) -> bool {
    guide(name).is_some()
}

pub fn write(name: &str, output: &mut dyn Write) -> io::Result<bool> {
    let Some((usage, description, options, example)) = guide(name) else {
        return Ok(false);
    };
    let options = options.replace('，', "\n  ");
    writeln!(
        output,
        "{name} - {description}\n\nUsage: {name} {usage}\n\n常用选项与说明\n  {options}\n  --help 显示此帮助并退出\n\nExample: {}",
        example.replace("{cmd}", name)
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::guide;

    #[test]
    fn every_published_command_has_a_unique_complete_guide() {
        let mut names = HashSet::new();
        for line in include_str!("help_zh.txt").lines() {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(fields.len(), 5, "{line}");
            assert!(fields[2..].iter().all(|field| !field.is_empty()), "{line}");
            for name in fields[0].split_whitespace() {
                assert!(names.insert(name), "duplicate guide for {name}");
                assert!(guide(name).is_some(), "invalid guide for {name}");
            }
        }
        for name in include_str!("commands.txt").split_whitespace() {
            assert!(names.contains(name), "missing guide for {name}");
        }
        for name in "alias unalias cd dirs pushd popd pwd echo printf read mapfile readarray declare typeset local export readonly unset set shopt ulimit umask enable shift let getopts hash type command builtin exec eval source . return exit logout break continue trap kill jobs fg bg wait disown history fc complete compgen compopt test [ true false :".split_whitespace() {
            assert!(names.contains(name), "missing builtin guide for {name}");
        }
    }
}
