use super::*;
const FRAME: [u16; 15] = [
    4, 8, 12, 17, 25, 33, 50, 75, 100, 150, 250, 400, 700, 1000, 2000,
];
const CALL: [u16; 15] = [
    10, 25, 50, 100, 150, 250, 400, 600, 1000, 1500, 2500, 4000, 6000, 10000, 30000,
];

fn bucket(bounds: &[u16; 15], ms: f64) -> usize {
    let rounded = ms.round();
    bounds.partition_point(|&bound| f64::from(bound) < rounded)
}

#[derive(Default)]
pub(super) struct Window {
    start: f64,
    frames: Vec<(String, [u64; 16])>,
    calls: Vec<((String, String), [u64; 16], u64)>,
}
impl Window {
    pub(super) fn remaining(&self, now: f64) -> f64 {
        60000. - (now - self.start)
    }
    pub(super) fn new(start: f64) -> Self {
        Self {
            start,
            ..Self::default()
        }
    }
    pub(super) fn frame(&mut self, scene: &str, ms: f64) {
        let scene = if self.frames.len() >= 10 && !self.frames.iter().any(|(name, _)| name == scene)
        {
            "other"
        } else {
            scene
        };
        let i = bucket(&FRAME, ms);
        if let Some((_, counts)) = self.frames.iter_mut().find(|(name, _)| name == scene) {
            counts[i] = counts[i].saturating_add(1);
        } else {
            let mut counts = [0; 16];
            counts[i] = 1;
            self.frames.push((scene.into(), counts));
        }
    }
    pub(super) fn call(&mut self, mut key: (String, String), ms: f64, status: Option<u16>) {
        if self.calls.len() >= 50 && !self.calls.iter().any(|(pair, ..)| pair == &key) {
            key = ("other".into(), "OTHER".into());
        }
        let i = bucket(&CALL, ms);
        let failed = u64::from(matches!(status, None | Some(500..=599)));
        if let Some((_, counts, n)) = self.calls.iter_mut().find(|(pair, ..)| pair == &key) {
            counts[i] = counts[i].saturating_add(1);
            *n = n.saturating_add(failed);
        } else {
            let mut counts = [0; 16];
            counts[i] = 1;
            self.calls.push((key, counts, failed));
        }
    }
    pub(super) fn events(self) -> impl Iterator<Item = (&'static str, Properties)> {
        self.frames
            .into_iter()
            .map(|(scene, counts)| {
                (
                    "$frame_stats",
                    Properties::from_iter([
                        ("$scene".into(), scene.into()),
                        ("$buckets".into(), counts.to_vec().into()),
                    ]),
                )
            })
            .chain(
                self.calls
                    .into_iter()
                    .map(|((endpoint, method), counts, failed)| {
                        (
                            "$network_stats",
                            Properties::from_iter([
                                ("$endpoint".into(), endpoint.into()),
                                ("$method".into(), method.into()),
                                ("$buckets".into(), counts.to_vec().into()),
                                ("$failed".into(), failed.into()),
                            ]),
                        )
                    }),
            )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ladders() {
        assert_eq!(
            FRAME,
            [
                4, 8, 12, 17, 25, 33, 50, 75, 100, 150, 250, 400, 700, 1000, 2000
            ]
        );
        assert_eq!(
            CALL,
            [
                10, 25, 50, 100, 150, 250, 400, 600, 1000, 1500, 2500, 4000, 6000, 10000, 30000
            ]
        );
        let mut frames = [0u64; 16];
        for ms in [3, 4, 5, 16, 17, 18, 700, 701, 2001] {
            frames[bucket(&FRAME, ms as f64)] += 1;
        }
        assert_eq!(frames, [2, 1, 0, 2, 1, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 1]);
        let mut calls = [0u64; 16];
        for ms in [10, 11, 30001] {
            calls[bucket(&CALL, ms as f64)] += 1;
        }
        assert_eq!(calls, [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(bucket(&CALL, 5.), 0);
        assert_eq!(bucket(&FRAME, 16.5), 3);
        assert_eq!(bucket(&FRAME, 17.5), 4);
    }
}
