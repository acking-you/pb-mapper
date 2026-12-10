//! One page out of a fully materialised listing.
//!
//! The relay answers every paginated administrator request by collecting and
//! sorting its whole table and then slicing one page out of it. Both the routing
//! runtime and the credential actor do that, and the SDK has to agree with them
//! on the page-size ceiling, so the slice and the ceiling live here — the bottom
//! layer all three can reach.

/// Largest page any listing will serve.
///
/// A protocol constant: the relay clamps to it, and the SDK rejects an oversized
/// request against it before sending. Both read it from here so the two sides
/// cannot drift apart silently.
pub const MAX_PAGE_SIZE: u16 = 1000;

/// Slice one page out of `all`, returning the items and the next page's index.
///
/// `page_size` is clamped into `1..=MAX_PAGE_SIZE`, so a caller asking for zero
/// still makes progress rather than getting an empty page forever. A `page` past
/// the end yields no items and no cursor.
///
/// Sorting belongs to the caller: every listing orders by different fields, and
/// the order is part of what that listing means.
pub fn paginate<T: Clone>(all: &[T], page: u32, page_size: u16) -> (Vec<T>, Option<u32>) {
    let page_size = page_size.clamp(1, MAX_PAGE_SIZE) as usize;
    let start = (page as usize).saturating_mul(page_size);
    let items = all.iter().skip(start).take(page_size).cloned().collect();
    let next_page = (start.saturating_add(page_size) < all.len()).then_some(page.saturating_add(1));
    (items, next_page)
}
