// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::{
    borrow::Cow,
    cmp::Ordering,
    mem::{swap, take},
};

use crate::{
    ir::UserNonLocal,
    vm::types::{ArrayMap, Value, str_to_num},
};

#[derive(Clone, Copy, Debug)]
pub(super) struct SortOrder {
    by: SortBy,
    descending: bool,
    untyped_first: bool,
}

#[derive(Clone, Copy, Debug)]
enum SortBy {
    IndexString,
    IndexNumber,
    ValueType,
    ValueString,
    ValueNumber,
}

struct SortKey<'k, 'a> {
    class: i8,
    rank: u64,
    text: Option<Cow<'k, [u8]>>,
    value: &'k Value<'a>,
    index: &'k [u8],
}

impl SortOrder {
    pub(super) const fn parse(name: &[u8]) -> Option<Self> {
        let (by, descending) = match name {
            b"@ind_str_asc" => (SortBy::IndexString, false),
            b"@ind_str_desc" => (SortBy::IndexString, true),
            b"@ind_num_asc" => (SortBy::IndexNumber, false),
            b"@ind_num_desc" => (SortBy::IndexNumber, true),
            b"@val_type_asc" => (SortBy::ValueType, false),
            b"@val_type_desc" => (SortBy::ValueType, true),
            b"@val_str_asc" => (SortBy::ValueString, false),
            b"@val_str_desc" => (SortBy::ValueString, true),
            b"@val_num_asc" => (SortBy::ValueNumber, false),
            b"@val_num_desc" => (SortBy::ValueNumber, true),
            _ => return None,
        };
        Some(Self { by, descending, untyped_first: false })
    }

    pub(super) const fn untyped_first(self) -> Self {
        Self { untyped_first: true, ..self }
    }

    pub(super) fn sorted_keys<'a>(self, array: &ArrayMap<'a>) -> Vec<Value<'a>> {
        let mut keys: Vec<_> = array
            .iter()
            .map(|(index, value)| self.by.key(index, value, self.untyped_first))
            .collect();
        keys.sort_unstable_by(SortKey::cmp);
        let index = |key: &SortKey| Value::new_string(key.index.into());
        if self.descending {
            keys.iter().rev().map(index).collect()
        } else {
            keys.iter().map(index).collect()
        }
    }
}

impl SortBy {
    fn key<'k, 'a>(
        self,
        index: &'k [u8],
        value: &'k Value<'a>,
        untyped_first: bool,
    ) -> SortKey<'k, 'a> {
        let key = |class, rank, text| SortKey { class, rank, text, value, index };
        let empty = Some(Cow::default());
        match self {
            Self::IndexString => key(0, text_rank(index), empty),
            Self::IndexNumber => key(0, num_rank(str_to_num(index)), empty),
            _ if untyped_first && value.is_untyped() => key(-1, 0, empty),
            _ if value.is_array() => key(2, 0, empty),
            Self::ValueType if !value.is_textual() => key(0, num_rank(value.to_num()), empty),
            Self::ValueType | Self::ValueString => {
                let class = i8::from(matches!(self, Self::ValueType));
                let text = value.to_bytes();
                key(class, text_rank(&text), Some(text))
            }
            Self::ValueNumber => {
                let text = (!value.is_number()).then(|| value.to_bytes());
                key(0, num_rank(value.to_num()), text)
            }
        }
    }
}

fn text_rank(text: &[u8]) -> u64 {
    let mut bytes = [0; 8];
    let len = text.len().min(8);
    bytes[..len].copy_from_slice(&text[..len]);
    u64::from_be_bytes(bytes)
}

const fn num_rank(num: f64) -> u64 {
    if num.is_nan() {
        return u64::MAX;
    }
    let bits = (num + 0.).to_bits();
    if num < 0. { !bits } else { bits | 1 << 63 }
}

impl SortKey<'_, '_> {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.class, self.rank)
            .cmp(&(other.class, other.rank))
            .then_with(|| self.cmp_text(other))
            .then_with(|| self.index.cmp(other.index))
    }

    fn cmp_text(&self, other: &Self) -> Ordering {
        match (&self.text, &other.text) {
            (Some(lhs), Some(rhs)) => lhs.cmp(rhs),
            (Some(lhs), None) => (**lhs).cmp(&other.value.to_bytes()),
            (None, Some(rhs)) => (*self.value.to_bytes()).cmp(rhs),
            (None, None) => Ordering::Equal,
        }
    }
}

#[derive(Debug)]
pub(super) struct Sorter<'a> {
    pub(super) fun: UserNonLocal,
    entries: Vec<(Value<'a>, Value<'a>)>,
    from: Vec<usize>,
    into: Vec<usize>,
    width: usize,
    left: usize,
    mid: usize,
    right: usize,
    end: usize,
    comparing: bool,
}

impl<'a> Sorter<'a> {
    pub(super) fn new(fun: UserNonLocal, entries: Vec<(Value<'a>, Value<'a>)>) -> Self {
        let len = entries.len();
        Self {
            fun,
            entries,
            from: (0..len).collect(),
            into: Vec::with_capacity(len),
            width: 1,
            left: 0,
            mid: 1.min(len),
            right: 1.min(len),
            end: 2.min(len),
            comparing: false,
        }
    }

    pub(super) fn next_comparison(&mut self, last: &Value<'a>) -> Option<[Value<'a>; 4]> {
        if take(&mut self.comparing) {
            let next = if last.to_num() > 0. {
                &mut self.right
            } else {
                &mut self.left
            };
            self.into.push(self.from[*next]);
            *next += 1;
        }
        while self.left == self.mid || self.right == self.end {
            self.into.extend_from_slice(&self.from[self.left..self.mid]);
            self.into
                .extend_from_slice(&self.from[self.right..self.end]);

            let len = self.from.len();
            if self.end == len {
                swap(&mut self.from, &mut self.into);
                self.into.clear();
                self.width *= 2;
                self.end = 0;
                if self.width >= len {
                    return None;
                }
            }
            self.left = self.end;
            self.mid = (self.left + self.width).min(len);
            self.right = self.mid;
            self.end = (self.mid + self.width).min(len);
        }
        self.comparing = true;
        let (i1, v1) = self.entries[self.from[self.left]].clone();
        let (i2, v2) = self.entries[self.from[self.right]].clone();
        Some([i1, v1, i2, v2])
    }

    pub(super) fn keys(&self) -> Vec<Value<'a>> {
        let key = |&i: &usize| self.entries[i].0.clone();
        self.from.iter().map(key).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_order_like_what_they_stand_for() {
        let nums = [
            f64::NEG_INFINITY,
            f64::MIN,
            -1.5,
            -1.,
            -f64::MIN_POSITIVE,
            0.,
            f64::MIN_POSITIVE,
            1.,
            1.5,
            f64::MAX,
            f64::INFINITY,
            f64::NAN,
        ];
        assert!(nums.is_sorted_by(|&a, &b| num_rank(a) < num_rank(b)));
        assert_eq!(num_rank(-0.), num_rank(0.));
        assert_eq!(num_rank(-f64::NAN), num_rank(f64::NAN));

        let texts: [&[u8]; 9] = [
            b"",
            b"\0",
            b"a",
            b"a\0",
            b"ab",
            b"abcdefgh",
            b"abcdefghi",
            b"b",
            b"\xff",
        ];
        assert!(texts.is_sorted_by(|a, b| text_rank(a) <= text_rank(b)));
        assert!(text_rank(b"abcdefgh") < text_rank(b"abcdefgi"));
    }

    #[test]
    fn sorter_is_a_stable_sort_that_skips_needless_comparisons() {
        for len in 0..70_i32 {
            let value = |i: i32| (i * 7919 % 31) / 2;
            let entries = (0..len)
                .map(|i| (Value::new_int(i), Value::new_int(value(i))))
                .collect();
            let mut sorter = Sorter::new(UserNonLocal(0), entries);
            let mut last = Value::new_untyped();
            let mut comparisons = 0;
            while let Some([_, v1, _, v2]) = sorter.next_comparison(&last) {
                last = &v1 - &v2;
                comparisons += 1;
            }
            let mut expected: Vec<_> = (0..len).collect();
            expected.sort_by_key(|&i| value(i));
            let actual: Vec<_> = sorter.keys().iter().map(Value::to_int).collect();
            assert_eq!(actual, expected);
            assert!(comparisons <= len * (32 - len.leading_zeros() as i32));
        }
    }
}
