//! The writer thread's half of the icon pack: each compiled `.dmi` or sound
//! file the pack already holds becomes a pointer into it, and the ones it does
//! not hold stay inside the round and go to the pack worker.

use crate::pack_worker::{INLINE, Link, STORED};
use replay_format::{RESOURCE_DMI, RESOURCE_SOUND, Record, pack};
use std::sync::atomic::Ordering;

/// `record`, or the StoredResource that stands in for it. Call
/// `Link::learn` once per tick first.
pub fn swap(record: Record, compiled: u32, link: &mut Link) -> Record {
	let Record::Resource { id, kind, bytes } = record else {
		return record;
	};
	if !matches!(kind, RESOURCE_DMI | RESOURCE_SOUND) || id >= compiled {
		return Record::Resource { id, kind, bytes };
	}
	let hash = pack::hash(&bytes);
	match link.find(&hash) {
		Some((offset, len)) => {
			STORED.fetch_add(1, Ordering::Relaxed);
			Record::StoredResource {
				id,
				kind,
				hash,
				offset,
				len,
			}
		}
		None => {
			INLINE.fetch_add(1, Ordering::Relaxed);
			link.offer(hash, bytes.clone());
			Record::Resource { id, kind, bytes }
		}
	}
}
