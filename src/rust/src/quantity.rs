//! Kubernetes quantities, as whole numbers: CPU in millicores, everything
//! else in bytes.

/// "250m" is 250, "2" is 2000, "1500000n" is 1 (rounded down).
pub fn cpu_millis(quantity: &str) -> Option<u64> {
    let text = quantity.trim();
    let (number, scale) = if let Some(n) = text.strip_suffix('n') {
        (n, 0.000_001)
    } else if let Some(n) = text.strip_suffix('u') {
        (n, 0.001)
    } else if let Some(n) = text.strip_suffix('m') {
        (n, 1.0)
    } else {
        (text, 1000.0)
    };
    let value: f64 = number.parse().ok()?;
    if value < 0.0 {
        return None;
    }
    Some((value * scale) as u64)
}

/// "128Mi" is 134217728, "1G" is 1000000000, "500" is 500.
pub fn bytes(quantity: &str) -> Option<u64> {
    let text = quantity.trim();
    const SUFFIXES: [(&str, f64); 13] = [
        ("Ki", 1024.0),
        ("Mi", 1024.0 * 1024.0),
        ("Gi", 1024.0 * 1024.0 * 1024.0),
        ("Ti", 1024.0 * 1024.0 * 1024.0 * 1024.0),
        ("Pi", 1024.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0),
        ("k", 1e3),
        ("K", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        // A memory quantity in thousandths of a byte is legal, and turns up
        // where a limit was worked out by dividing.
        ("m", 0.001),
        ("", 1.0),
    ];
    for (suffix, scale) in SUFFIXES {
        if let Some(number) = text.strip_suffix(suffix) {
            if let Ok(value) = number.parse::<f64>() {
                if value < 0.0 {
                    return None;
                }
                return Some((value * scale) as u64);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu() {
        assert_eq!(cpu_millis("250m"), Some(250));
        assert_eq!(cpu_millis("2"), Some(2000));
        assert_eq!(cpu_millis("0.5"), Some(500));
        assert_eq!(cpu_millis("1500000n"), Some(1));
        assert_eq!(cpu_millis("250u"), Some(0));
        assert_eq!(cpu_millis("lots"), None);
    }

    #[test]
    fn memory() {
        assert_eq!(bytes("128Mi"), Some(134_217_728));
        assert_eq!(bytes("1Gi"), Some(1_073_741_824));
        assert_eq!(bytes("1G"), Some(1_000_000_000));
        assert_eq!(bytes("500"), Some(500));
        assert_eq!(bytes("64Ki"), Some(65_536));
        assert_eq!(bytes("1000m"), Some(1));
        assert_eq!(bytes("big"), None);
    }
}
