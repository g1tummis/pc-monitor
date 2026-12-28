//! Windows performance counters: the same source Task Manager and Performance Monitor use.
use windows::{Win32::System::Performance::*, core::HSTRING};

pub struct Query {
    query: PDH_HQUERY,
}

#[derive(Clone, Copy)]
pub struct Counter(PDH_HCOUNTER);

impl Query {
    pub fn new() -> Option<Self> {
        let mut query = PDH_HQUERY::default();
        (unsafe { PdhOpenQueryW(None, 0, &mut query) } == 0).then_some(Self { query })
    }

    pub fn add(&self, path: &str) -> Option<Counter> {
        let mut c = PDH_HCOUNTER::default();
        let r = unsafe { PdhAddEnglishCounterW(self.query, &HSTRING::from(path), 0, &mut c) };
        (r == 0).then_some(Counter(c))
    }

    pub fn collect(&self) {
        unsafe { PdhCollectQueryData(self.query) };
    }
}

impl Counter {
    pub fn value(self) -> Option<f64> {
        let mut v = PDH_FMT_COUNTERVALUE::default();
        let r = unsafe { PdhGetFormattedCounterValue(self.0, FORMAT, None, &mut v) };
        (r == 0).then(|| unsafe { v.Anonymous.doubleValue })
    }

    /// Every instance of a wildcard counter, as (instance name, value).
    pub fn values(self) -> Vec<(String, f64)> {
        let (mut size, mut count) = (0u32, 0u32);
        unsafe { PdhGetFormattedCounterArrayW(self.0, FORMAT, &mut size, &mut count, None) };
        if size == 0 {
            return vec![];
        }
        // u64 storage keeps the items correctly aligned.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        let r = unsafe { PdhGetFormattedCounterArrayW(self.0, FORMAT, &mut size, &mut count, Some(items)) };
        if r != 0 {
            return vec![];
        }
        (0..count as usize)
            .filter_map(|i| unsafe {
                let it = &*items.add(i);
                (it.FmtValue.CStatus <= 1)
                    .then(|| (it.szName.to_string().unwrap_or_default(), it.FmtValue.Anonymous.doubleValue))
            })
            .collect()
    }
}

// 0x8000 is PDH_FMT_NOCAP100: a boosted CPU runs above 100% of its normal speed.
const FORMAT: PDH_FMT = PDH_FMT(PDH_FMT_DOUBLE.0 | 0x8000);
