use super::options::{
    CliOutcome, CommonCliFlags, insert_opt, resolve_cli_cwd, split_flag, take_value,
    try_forward_cli_ipc, unknown_option_error,
};
use serde_json::{Map, Value, json};

fn parse_locator(raw: &str) -> Result<Value, CliOutcome> {
    if let Some((path, symbol)) = raw.split_once("::")
        && !path.is_empty()
        && !symbol.is_empty()
    {
        return Ok(json!({"path":path, "symbol":symbol}));
    }
    if let Some((path, range)) = raw.rsplit_once(':')
        && !path.is_empty()
    {
        if let Some((start, end)) = range.split_once('-')
            && let Ok(start) = start.parse::<usize>()
        {
            if end.is_empty() {
                return Ok(json!({"path":path, "startLine":start}));
            }
            if let Ok(end) = end.parse::<usize>() {
                return Ok(json!({"path":path, "startLine":start, "endLine":end}));
            }
        }
        if let Some((line, radius)) = range.split_once('~')
            && let Ok(line) = line.parse::<usize>()
        {
            if radius.is_empty() {
                return Ok(json!({"path":path,"line":line}));
            }
            if let Ok(radius) = radius.parse::<usize>() {
                return Ok(json!({"path":path, "line":line, "radius":radius}));
            }
        }
    }
    // A drive colon is valid in both absolute and drive-relative Windows paths.
    let drive = raw.as_bytes().get(1) == Some(&b':') && raw.as_bytes()[0].is_ascii_alphabetic();
    let path = if drive { &raw[2..] } else { raw };
    if !raw.trim().is_empty()
        && !path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(path)
            .contains(':')
    {
        return Ok(json!({"path":raw}));
    }
    Err(CliOutcome::usage_err(format!(
        "Invalid slice '{raw}'. Use path, path:10-, path:10-40, path:42~8 or path::Symbol."
    )))
}

pub(super) async fn run_read_cli(
    args: &[String],
    stdin: Option<&str>,
) -> Result<CliOutcome, CliOutcome> {
    let mut common = CommonCliFlags::new();
    let mut slices = Vec::new();
    let mut encoding = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--" {
            for arg in &args[i + 1..] {
                slices.push(parse_locator(arg)?);
            }
            break;
        }
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--encoding" => encoding = Some(take_value(args, &mut i, inline, flag)?),
            "-h" | "--help" => {
                return Ok(CliOutcome::ok(
                    super::subcommand_help_text("read").unwrap_or_default(),
                ));
            }
            _ if common.try_parse_flag(flag, inline, args, &mut i, true, true)? => {}
            other if other.starts_with('-') => return Err(unknown_option_error("read", other)),
            _ => slices.push(parse_locator(&args[i])?),
        }
        i += 1;
    }
    let (mut payload, json_cwd) = if common.wants_json(!slices.is_empty(), stdin) {
        if !slices.is_empty() {
            return Err(CliOutcome::usage_err(
                "Use positional slices or JSON input separately.",
            ));
        }
        common
            .load_json_object(
                stdin,
                "read",
                Some("slices"),
                None,
                "Expected {slices:[...]} or an array.",
            )
            .await?
    } else {
        (Map::from_iter([("slices".into(), json!(slices))]), None)
    };
    common.raise_default_max_bytes_for_json_max_chars(&payload);
    insert_opt(&mut payload, "maxChars", common.max_chars);
    insert_opt(&mut payload, "encoding", encoding);
    let cwd = resolve_cli_cwd(common.cwd.as_deref(), json_cwd.as_deref())?;
    let cfg = common.runtime_config();
    if let Some(out) =
        try_forward_cli_ipc("read_slices", &mut payload, &cwd, &cfg, common.no_ipc).await
    {
        return Ok(out);
    }
    Ok(CliOutcome::from_tool_output(
        agyrs_outline::run_read_slices(Value::Object(payload), &cwd, cfg).await,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locators_preserve_drive_and_qualified_member_names() {
        assert_eq!(
            parse_locator(r"C:\foo.rs:3-5").expect("range"),
            json!({"path":r"C:\foo.rs","startLine":3,"endLine":5})
        );
        assert_eq!(
            parse_locator("a.rs::Point::new").expect("symbol")["symbol"],
            "Point::new"
        );
        assert_eq!(parse_locator("a.rs:42~8").expect("hit")["radius"], 8);
        for path in [
            "ordinary.rs",
            r"C:\src\file.rs",
            r"C:relative.rs",
            r"\\?\C:\src\file.rs",
        ] {
            assert_eq!(
                parse_locator(path).expect("bare file"),
                json!({"path":path})
            );
        }
        assert_eq!(
            parse_locator("a:3-5").expect("one-letter filename"),
            json!({"path":"a","startLine":3,"endLine":5})
        );
        assert_eq!(
            parse_locator("a.rs:12-").expect("resume"),
            json!({"path":"a.rs","startLine":12})
        );
        assert!(parse_locator("a.rs:bad~").is_err());
    }
}
