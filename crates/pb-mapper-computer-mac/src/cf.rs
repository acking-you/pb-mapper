//! Core Foundation glue: strings, numbers and dictionary values.

use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, ConcreteType,
};

/// `dictionary`'s value for `key` as `T`.
pub(super) fn value<T: ConcreteType>(
    dictionary: &CFDictionary,
    key: &CFString,
) -> Option<CFRetained<T>> {
    // SAFETY: only read through, with a CF string key; every value of a CF
    // dictionary is a CF type.
    let typed: &CFDictionary<CFString, CFType> =
        unsafe { &*(dictionary as *const CFDictionary).cast() };
    typed.get(key)?.downcast::<T>().ok()
}

pub(super) fn string(dictionary: &CFDictionary, key: &CFString) -> Option<String> {
    value::<CFString>(dictionary, key).map(|s| s.to_string())
}

pub(super) fn number(dictionary: &CFDictionary, key: &CFString) -> Option<i64> {
    value::<CFNumber>(dictionary, key)?.as_i64()
}

/// A CF value as text, where it is text, a number or a boolean.
pub(super) fn text(value: &CFType) -> Option<String> {
    if let Some(string) = value.downcast_ref::<CFString>() {
        return Some(string.to_string());
    }
    if let Some(boolean) = value.downcast_ref::<CFBoolean>() {
        return Some(boolean.as_bool().to_string());
    }
    if let Some(number) = value.downcast_ref::<CFNumber>() {
        return number
            .as_i64()
            .map(|n| n.to_string())
            .or_else(|| number.as_f64().map(|n| n.to_string()));
    }
    None
}

/// A dictionary of `pairs`, as the APIs that take one want it.
pub(super) fn dictionary(pairs: &[(&CFString, &CFType)]) -> CFRetained<CFDictionary> {
    let (keys, values): (Vec<&CFString>, Vec<&CFType>) = pairs.iter().copied().unzip();
    let typed = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
    // SAFETY: a dictionary of CF keys and values is an opaque dictionary.
    unsafe { CFRetained::cast_unchecked(typed) }
}
