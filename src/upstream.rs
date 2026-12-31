use std::ffi::OsString;
use std::io::{self, Write};
use std::iter::once;
use uucore::{locale, panic};

type Utility = fn(std::vec::IntoIter<OsString>) -> i32;

pub fn resolve(name: &str) -> Option<Utility> {
    Some(match name {
        "base32" => uu_base32::uumain,
        "base64" => uu_base64::uumain,
        "basename" => uu_basename::uumain,
        "cksum" => uu_cksum::uumain,
        "comm" => uu_comm::uumain,
        "csplit" => uu_csplit::uumain,
        "date" => uu_date::uumain,
        "dd" => uu_dd::uumain,
        "dirname" => uu_dirname::uumain,
        "env" => uu_env::uumain,
        "expand" => uu_expand::uumain,
        "expr" => uu_expr::uumain,
        "fmt" => uu_fmt::uumain,
        "fold" => uu_fold::uumain,
        "join" => uu_join::uumain,
        "less" => crate::less::less,
        "ln" => uu_ln::uumain,
        "md5sum" => uu_md5sum::uumain,
        "mktemp" => uu_mktemp::uumain,
        "more" => crate::pager::more,
        "nl" => uu_nl::uumain,
        "od" => uu_od::uumain,
        "paste" => uu_paste::uumain,
        "pr" => uu_pr::uumain,
        "readlink" => uu_readlink::uumain,
        "realpath" => uu_realpath::uumain,
        "seq" => uu_seq::uumain,
        "sha1sum" => uu_sha1sum::uumain,
        "sha224sum" => uu_sha224sum::uumain,
        "sha256sum" => uu_sha256sum::uumain,
        "sha384sum" => uu_sha384sum::uumain,
        "sha512sum" => uu_sha512sum::uumain,
        "shuf" => uu_shuf::uumain,
        "sleep" => uu_sleep::uumain,
        "split" => uu_split::uumain,
        #[cfg(unix)]
        "stat" => uu_stat::uumain,
        "tac" => uu_tac::uumain,
        "timeout" => uu_timeout::uumain,
        "truncate" => uu_truncate::uumain,
        "uname" => uu_uname::uumain,
        "unexpand" => uu_unexpand::uumain,
        "yes" => uu_yes::uumain,
        "zless" => crate::less::zless,
        "zmore" => crate::pager::zmore,
        _ => return None,
    })
}

pub fn run(name: &str, utility: Utility, arguments: &[OsString]) -> i32 {
    panic::preserve_inherited_sigpipe();
    panic::mute_sigpipe_panic();
    if let Err(error) = locale::setup_localization(name) {
        eprintln!("{name}: cannot initialize localization: {error}");
        return 99;
    }
    let arguments: Vec<_> = once(name.into()).chain(arguments.iter().cloned()).collect();
    let status = utility(arguments.into_iter());
    if let Err(error) = io::stdout().flush()
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("{name}: {error}");
        return 1;
    }
    status
}
