use crate::native;
use serde_json::{Value, json};

pub(crate) fn build(addresses: &[u64]) -> (Vec<Value>, Vec<Value>) {
    // Slot reuse or a refresh can reassign slot indexes between find and module.
    let version = native::generation();
    let result = build_with(addresses, |addr| {
        let slot = native::find(addr)?;
        Some((slot, native::module(slot)?))
    });
    if version % 2 != 0 || version != native::generation() {
        return Default::default();
    }
    result
}

pub(super) fn build_with(
    addresses: &[u64],
    lookup: impl Fn(u64) -> Option<(usize, native::ModuleInfo)>,
) -> (Vec<Value>, Vec<Value>) {
    build_resolved(addresses, lookup, |addr, _| native::function_name(addr))
}
pub(crate) fn build_resolved(
    addresses: &[u64],
    lookup: impl Fn(u64) -> Option<(usize, native::ModuleInfo)>,
    resolve: impl Fn(u64, &native::ModuleInfo) -> Option<String>,
) -> (Vec<Value>, Vec<Value>) {
    let mut frames = Vec::new();
    let mut modules = Vec::new();
    let mut slots = Vec::new();
    let mut bytes = 2;
    for &addr in addresses {
        let Some((slot, mut info)) = lookup(addr) else {
            continue;
        };
        let index = if let Some(i) = slots.iter().position(|&s| s == slot) {
            i
        } else {
            if modules.len() == 50 {
                continue;
            }
            let mut entry =
                json!({"name":info.name,"base":format!("{:#x}",info.base),"arch":info.arch});
            if let Some(id) = &info.debug_id {
                entry["debug_id"] = json!(id);
            }
            let mut size = entry.to_string().len();
            while size > 512 && !info.name.is_empty() {
                info.name.pop();
                entry["name"] = json!(info.name);
                size = entry.to_string().len();
            }
            size += usize::from(!modules.is_empty());
            if bytes + size > 16384 {
                continue;
            }
            bytes += size;
            slots.push(slot);
            modules.push(entry);
            modules.len() - 1
        };
        let mut frame = json!({"kind":"native","addr":format!("{addr:#x}"),"module":index,"in_app":info.in_app});
        if let Some(name) = (!info.in_app).then(|| resolve(addr, &info)).flatten() {
            frame["function"] = json!(name);
        }
        frames.push(frame);
        if frames.len() == 100 {
            break;
        }
    }
    (frames, modules)
}
