/// Resizing a DXGI swap chain drains the GPU. Keep a small amount of space
/// during a zoom or a clipped drag, but never at the expense of the image
/// budget. A stationary pin starts with an exact-size allocation.
pub(super) fn allocation(
    visible: [u32; 2],
    current: Option<[u32; 2]>,
    limit: u32,
    source: u64,
    budget: u64,
) -> Option<([u32; 2], u64)> {
    if visible.iter().any(|&n| n == 0 || n > limit) {
        return None;
    }
    let cost = |[w, h]: [u32; 2]| {
        // Retain the previous conservative three-buffer accounting.
        (u64::from(w) * u64::from(h))
            .checked_mul(12)?
            .checked_add(source)
            .filter(|&bytes| bytes <= budget)
    };
    if let Some(old) = current {
        let target = std::array::from_fn(|i| {
            let n = visible[i];
            if (n..=n.saturating_add(255)).contains(&old[i]) {
                old[i]
            } else {
                n.saturating_add(128 - n % 128).min(limit)
            }
        });
        if let Some(bytes) = cost(target) {
            return Some((target, bytes));
        }
    }
    Some((visible, cost(visible)?))
}

#[cfg(test)]
mod tests {
    use super::allocation;

    #[test]
    fn clipped_drag_and_zoom_reuse_storage_without_stale_clipping() {
        let mut current = None;
        let mut changes = 0;
        for width in (720..=1120).chain((720..1120).rev()) {
            let (extent, cost) =
                allocation([width, 600], current, 16384, 1000, 100_000_000).unwrap();
            assert!(extent[0] >= width && extent[0] <= width + 255);
            assert_eq!(extent[1], 600);
            assert_eq!(cost, u64::from(extent[0]) * 600 * 12 + 1000);
            changes += usize::from(current != Some(extent));
            current = Some(extent);
        }
        assert!(changes <= 9, "{changes} swap chain resizes");
    }

    #[test]
    fn tight_budget_and_device_limit_take_priority_over_slack() {
        let need = 500 * 401 * 12 + 800;
        let request = |limit, budget| allocation([500, 401], Some([499, 500]), limit, 800, budget);
        assert_eq!(request(1024, need), Some(([500, 401], need)));
        assert_eq!(request(1024, need - 1), None);
        assert_eq!(request(499, u64::MAX), None);
        assert_eq!(request(501, u64::MAX).unwrap().0, [501, 500]);
        assert!(allocation([1, 1], None, 1, u64::MAX, u64::MAX).is_none());
    }
}
