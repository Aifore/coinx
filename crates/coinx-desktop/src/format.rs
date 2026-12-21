use coinx_core::Portfolio;
use rust_decimal::Decimal;

pub type Amount = Option<Decimal>;

fn grouped(value: Decimal, places: u32, signed: bool) -> String {
    let rounded = value.round_dp(places);
    let sign = if rounded < Decimal::ZERO || (signed && value < Decimal::ZERO) {
        "-"
    } else if signed {
        "+"
    } else {
        ""
    };
    let digits = format!("{:.*}", places as usize, rounded.abs());
    let whole = digits.find('.').unwrap_or(digits.len());
    let mut out = String::from(sign);
    for (index, ch) in digits.char_indices() {
        if index > 0 && index < whole && (whole - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn integer(amount: Amount) -> String {
    amount.map_or_else(|| "未取得".into(), |v| grouped(v, 0, false))
}

pub fn money(amount: Amount, signed: bool) -> String {
    amount.map_or_else(
        || "未取得".into(),
        |v| {
            if !signed && v.abs() < Decimal::ONE {
                return number(Some(v));
            }
            let small = signed && !v.is_zero() && v.abs() < Decimal::new(5, 3);
            grouped(v, if small { 8 } else { 2 }, signed)
        },
    )
}

pub fn number(amount: Amount) -> String {
    let Some(value) = amount else {
        return "—".into();
    };
    let mut places = 2;
    if !value.is_zero() && value.abs() < Decimal::ONE {
        let significant = value.mantissa().unsigned_abs().ilog10() + 1;
        places = (value.scale() + 4 - significant).min(28);
    }
    grouped(value, places, false)
}

pub fn percent(amount: Amount, signed: bool) -> String {
    amount.map_or_else(|| "—".into(), |v| format!("{}%", grouped(v, 1, signed)))
}

pub fn headline(p: &Portfolio, btc: bool) -> String {
    if btc {
        return match p.btc.price {
            Some(price) => format!("₿ {} {}", integer(Some(price)), percent(p.btc.change, true)),
            None => "₿ 未取得".into(),
        };
    }
    match (p.spot.summary.day, p.contract.summary.day) {
        (Some(a), Some(b)) => format!("₿ {}", integer(a.checked_add(b))),
        (Some(a), None) => format!("₿ 仅现货 {}", integer(Some(a))),
        (None, Some(b)) => format!("₿ 仅合约 {}", integer(Some(b))),
        _ => "₿ 未取得".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headline_rounds_after_summing_and_keeps_btc_sign() {
        let mut p = Portfolio::default();
        p.spot.summary.day = Some(Decimal::new(9994, 1));
        p.contract.summary.day = Some(Decimal::new(4, 1));
        assert_eq!(headline(&p, false), "₿ 1,000");
        p.spot.summary.day = None;
        p.contract.summary.day = Some(Decimal::new(-12, 1));
        assert_eq!(headline(&p, false), "₿ 仅合约 -1");
        p.btc.price = Some(Decimal::new(476548, 1));
        p.btc.change = Some(Decimal::new(12, 1));
        assert_eq!(headline(&p, true), "₿ 47,655 +1.2%");
    }

    #[test]
    fn preserve_small_moves_and_unknown_amounts() {
        assert_eq!(number(Some(Decimal::new(12345, 9))), "0.00001234");
        assert_eq!(money(Some(Decimal::new(123, 6)), false), "0.0001230");
        assert_eq!(money(Some(Decimal::new(-23, 6)), true), "-0.00002300");
        assert_eq!(percent(Some(Decimal::new(-1, 3)), true), "-0.0%");
        assert_eq!(money(None, true), "未取得");
        assert_eq!(integer(Some(Decimal::new(125, 1))), "12");
    }
}
