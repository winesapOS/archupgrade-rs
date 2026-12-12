use std::cmp::Ordering;

use crate::spec::schema::VersionOp;

#[must_use]
pub fn vercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }

    let (epoch_a, ver_a, rel_a) = parse_evr(a);
    let (epoch_b, ver_b, rel_b) = parse_evr(b);

    let epoch_ord = rpmvercmp(epoch_a, epoch_b);
    if epoch_ord != Ordering::Equal {
        return epoch_ord;
    }

    let ver_ord = rpmvercmp(ver_a, ver_b);
    if ver_ord != Ordering::Equal {
        return ver_ord;
    }

    match (rel_a, rel_b) {
        (Some(ra), Some(rb)) => rpmvercmp(ra, rb),
        _ => Ordering::Equal,
    }
}

#[must_use]
pub fn matches_version_op(installed: &str, op: VersionOp, target: &str) -> bool {
    let ord = vercmp(installed, target);
    match op {
        VersionOp::Eq => ord == Ordering::Equal,
        VersionOp::Neq => ord != Ordering::Equal,
        VersionOp::Lt => ord == Ordering::Less,
        VersionOp::Lte => ord != Ordering::Greater,
        VersionOp::Gt => ord == Ordering::Greater,
        VersionOp::Gte => ord != Ordering::Less,
    }
}

fn parse_evr(input: &str) -> (&str, &str, Option<&str>) {
    let bytes = input.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }

    let (epoch, rest) = if idx < bytes.len() && bytes[idx] == b':' {
        let ep = if idx == 0 { "0" } else { &input[..idx] };
        (ep, &input[idx + 1..])
    } else {
        ("0", input)
    };

    match rest.rfind('-') {
        Some(dash) => (epoch, &rest[..dash], Some(&rest[dash + 1..])),
        None => (epoch, rest, None),
    }
}

fn rpmvercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }

    let ba = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = 0;
    let mut j = 0;

    while i < ba.len() && j < bb.len() {
        let start_i = i;
        let start_j = j;

        while i < ba.len() && !ba[i].is_ascii_alphanumeric() {
            i += 1;
        }
        while j < bb.len() && !bb[j].is_ascii_alphanumeric() {
            j += 1;
        }

        if i == ba.len() || j == bb.len() {
            return compare_trailing(ba, bb, start_i, start_j, i, j);
        }

        let sep_a = i - start_i;
        let sep_b = j - start_j;
        if sep_a != sep_b {
            return sep_a.cmp(&sep_b);
        }

        let seg_start_i = i;
        let seg_start_j = j;
        if ba[i].is_ascii_digit() {
            while i < ba.len() && ba[i].is_ascii_digit() {
                i += 1;
            }
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            if j == seg_start_j {
                return Ordering::Greater;
            }
            let ord = compare_numeric(&ba[seg_start_i..i], &bb[seg_start_j..j]);
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            while i < ba.len() && ba[i].is_ascii_alphabetic() {
                i += 1;
            }
            while j < bb.len() && bb[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j == seg_start_j {
                return Ordering::Less;
            }
            let ord = ba[seg_start_i..i].cmp(&bb[seg_start_j..j]);
            if ord != Ordering::Equal {
                return ord;
            }
        }
    }

    compare_trailing(ba, bb, i, j, i, j)
}

fn compare_numeric(a: &[u8], b: &[u8]) -> Ordering {
    let trimmed_a = strip_leading_zeros(a);
    let trimmed_b = strip_leading_zeros(b);
    trimmed_a
        .len()
        .cmp(&trimmed_b.len())
        .then_with(|| trimmed_a.cmp(trimmed_b))
}

fn strip_leading_zeros(bytes: &[u8]) -> &[u8] {
    let first_nonzero = bytes.iter().position(|&b| b != b'0').unwrap_or(bytes.len());
    &bytes[first_nonzero..]
}

fn compare_trailing(ba: &[u8], bb: &[u8], ptr_i: usize, ptr_j: usize, i: usize, j: usize) -> Ordering {
    if i == ba.len() && j == bb.len() {
        return Ordering::Equal;
    }

    // Pacman rule: remaining alpha loses to empty, remaining non-alpha beats empty.
    let a_empty = ptr_i >= ba.len();
    let a_alpha = ba.get(ptr_i).is_some_and(u8::is_ascii_alphabetic);
    let b_alpha = bb.get(ptr_j).is_some_and(u8::is_ascii_alphabetic);

    if (a_empty && !b_alpha) || a_alpha {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}
