//! Reuse retired mappings only. Live code, including a pending fallback,
//! exclusively owns its RX mapping until the last native call has returned.
use memmap2::{Mmap, MmapMut};
use std::cell::RefCell;

const SMALL: usize = 4096;
const CAPACITY: usize = 8;

thread_local! {
    // Keep mappings executable until reuse. One RX -> RW transition on
    // checkout replaces an unmap, a fresh mapping and its first-write fault.
    static RETIRED: RefCell<Vec<Mmap>> = const { RefCell::new(Vec::new()) };
}

fn enabled() -> bool {
    #[cfg(feature = "jit-timing")]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("WUSTITE_NO_PAGE_POOL").is_none())
    }
    #[cfg(not(feature = "jit-timing"))]
    true
}
pub(in crate::vm::jit) struct Page {
    mapping: Option<Mmap>,
    len: usize,
}

impl std::ops::Deref for Page {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.mapping.as_ref().expect("live page")[..self.len]
    }
}

impl AsRef<[u8]> for Page {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        if enabled()
            && let Some(mapping) = self.mapping.take()
            && mapping.len() == SMALL
        {
            // A thread may already be destroying its pool.
            let _ = RETIRED.try_with(|pool| {
                if let Ok(mut pool) = pool.try_borrow_mut()
                    && pool.len() < CAPACITY
                {
                    pool.push(mapping);
                }
            });
        }
    }
}

pub(in crate::vm::jit) fn install_text(text: &[u8]) -> Option<Page> {
    if text.is_empty() {
        return None;
    }
    #[cfg(feature = "jit-timing")]
    crate::vm::jit::runtime::timing::installing(text.len());
    let recycled = if enabled() && text.len() <= SMALL {
        RETIRED
            .try_with(|pool| pool.try_borrow_mut().ok()?.pop())
            .ok()
            .flatten()
    } else {
        None
    };
    let recycled = recycled.and_then(|page| page.make_mut().ok());
    #[cfg(feature = "jit-timing")]
    let hit = recycled.is_some();
    let mut writable = match recycled {
        Some(page) => page,
        None => MmapMut::map_anon(text.len().max(SMALL)).ok()?,
    };
    writable[..text.len()].copy_from_slice(text);
    // Never leave a previous, longer image executable after the new text.
    writable[text.len()..].fill(0xcc);
    let page = writable.make_exec().ok()?;
    #[cfg(feature = "jit-timing")]
    crate::vm::jit::runtime::timing::installed(hit);
    Some(Page {
        mapping: Some(page),
        len: text.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_only_retired_pages_and_hide_padding() {
        let live = install_text(&[0xc3]).unwrap();
        let old = install_text(&[0x90; 128]).unwrap();
        let address = old.as_ptr();
        drop(old);
        let next = install_text(&[0x90, 0xc3]).unwrap();
        assert_eq!(next.as_ptr(), address);
        assert_ne!(live.as_ptr(), next.as_ptr());
        assert_eq!(next.as_ref(), &[0x90, 0xc3]);
        assert_eq!(live.as_ref(), &[0xc3]);
        assert_eq!(next.mapping.as_ref().unwrap()[2], 0xcc);
        assert!(install_text(&[]).is_none());
    }

    #[test]
    fn bounded_pool_skips_oversize_code() {
        let pages: Vec<_> = (0..CAPACITY + 3)
            .map(|_| install_text(&[0xc3]).unwrap())
            .collect();
        drop(pages);
        RETIRED.with(|pool| assert_eq!(pool.borrow().len(), CAPACITY));
        let large = install_text(&[0xcc; SMALL + 1]).unwrap();
        assert_eq!(large.len(), SMALL + 1);
        drop(large);
        RETIRED.with(|pool| assert_eq!(pool.borrow().len(), CAPACITY));
    }
}
