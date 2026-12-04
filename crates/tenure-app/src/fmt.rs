//! Numbers and names, the way they are shown.

/// "393 MB". Binary multiples with the labels Windows uses.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} bytes");
    }
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let digits = if value >= 100.0 { 0 } else if value >= 10.0 { 1 } else { 2 };
    format!("{value:.digits$} {}", UNITS[unit])
}

/// "1,001,666".
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "1.2 M" for places where the exact count does not matter.
pub fn compact(n: u64) -> String {
    match n {
        0..=9_999 => count(n),
        10_000..=999_999 => format!("{:.0} K", n as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1} M", n as f64 / 1e6),
        _ => format!("{:.1} B", n as f64 / 1e9),
    }
}

/// `java/util/HashMap$Node` as Java writes it: `java.util.HashMap$Node`.
pub fn class(name: &str) -> String {
    name.replace('/', ".")
}

/// The class without its package, and the package: ("HashMap$Node", "java.util").
pub fn class_parts(name: &str) -> (String, String) {
    let dotted = class(name);
    match dotted.rfind('.') {
        Some(at) if at > 0 => (dotted[at + 1..].to_string(), dotted[..at].to_string()),
        _ => (dotted, String::new()),
    }
}

pub fn percent(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "–".into();
    }
    let p = part as f64 * 100.0 / whole as f64;
    if p >= 10.0 {
        format!("{p:.0}%")
    } else {
        format!("{p:.1}%")
    }
}

pub fn duration(ms: u64) -> String {
    match ms {
        0..=999 => format!("{ms} ms"),
        1000..=59_999 => format!("{:.1} s", ms as f64 / 1e3),
        _ => format!("{} min {} s", ms / 60_000, ms % 60_000 / 1000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(412_316_860), "393 MB");
        assert_eq!(bytes(1536), "1.50 KB");
        assert_eq!(count(1_001_666), "1,001,666");
        assert_eq!(count(999), "999");
        assert_eq!(class_parts("java/util/HashMap$Node"), ("HashMap$Node".into(), "java.util".into()));
        assert_eq!(class_parts("byte[]"), ("byte[]".into(), String::new()));
        // Real runs spell names with dots; the demo and HPROF internals with slashes.
        assert_eq!(class_parts("java.util.HashMap$Node"), ("HashMap$Node".into(), "java.util".into()));
        assert_eq!(class_parts("com.Foo[]"), ("Foo[]".into(), "com".into()));
        assert_eq!(class_parts("com/Foo$Bar[]"), ("Foo$Bar[]".into(), "com".into()));
        assert_eq!(class_parts("java.lang.Object[][]"), ("Object[][]".into(), "java.lang".into()));
        assert_eq!(class_parts("Foo"), ("Foo".into(), String::new()));
        assert_eq!(percent(1, 3), "33%");
    }
}
