//! Allocation-free accounting for public-call unavailability envelopes.
//! This is host observation, not an independently observed runtime lock lifetime.
#[derive(Clone, Debug)]
pub struct Window<const N: usize> {
    pub first_call: u64,
    pub last_call: u64,
    pub calls: u64,
    pub zero_slice_calls: u64,
    pub start_ns: u128,
    pub end_ns: u128,
    pub api_ns: u128,
    pub max_api_ns: u128,
    pub timings: [u128; N],
    pub phase_calls: [u64; 12],
    pub phase_entries: [u64; 12],
    pub phase_mask_changes: u64,
    last_phase_mask: u16,
}
impl<const N: usize> Window<N> {
    pub fn wall_ns(&self) -> u128 {
        self.end_ns - self.start_ns
    }
    pub fn outside_api_ns(&self) -> Option<u128> {
        self.wall_ns().checked_sub(self.api_ns)
    }
}
#[derive(Debug)]
pub struct Windows<const N: usize> {
    pub count: u64,
    pub total_ns: u128,
    pub max_ns: u128,
    pub winning: Option<Window<N>>,
    current: Option<Window<N>>,
}
impl<const N: usize> Default for Windows<N> {
    fn default() -> Self {
        Self {
            count: 0,
            total_ns: 0,
            max_ns: 0,
            winning: None,
            current: None,
        }
    }
}
impl<const N: usize> Windows<N> {
    pub fn observe(
        &mut self,
        call: u64,
        start_ns: u128,
        end_ns: u128,
        open: bool,
        slices: u64,
        timings: [u128; N],
        phase_mask: u16,
    ) -> Result<(), &'static str> {
        let api_ns = end_ns
            .checked_sub(start_ns)
            .ok_or("API clock moved backwards")?;
        if let Some(current) = &self.current {
            if start_ns < current.end_ns {
                return Err("overlapping API observations");
            }
            if call != current.last_call + 1 {
                return Err("missing call inside unavailable window");
            }
        }
        let window = self.current.get_or_insert_with(|| Window {
            first_call: call,
            last_call: call,
            calls: 0,
            zero_slice_calls: 0,
            start_ns,
            end_ns: start_ns,
            api_ns: 0,
            max_api_ns: 0,
            timings: [0; N],
            phase_calls: [0; 12],
            phase_entries: [0; 12],
            phase_mask_changes: 0,
            last_phase_mask: 0,
        });
        window.last_call = call;
        window.end_ns = end_ns;
        window.calls += 1;
        window.zero_slice_calls += u64::from(slices == 0);
        window.api_ns += api_ns;
        window.max_api_ns = window.max_api_ns.max(api_ns);
        for (total, amount) in window.timings.iter_mut().zip(timings) {
            *total += amount;
        }
        if window.calls > 1 && phase_mask != window.last_phase_mask {
            window.phase_mask_changes += 1;
        }
        for i in 0..12 {
            let bit = 1 << i;
            window.phase_calls[i] += u64::from(phase_mask & bit != 0);
            window.phase_entries[i] +=
                u64::from(phase_mask & bit != 0 && window.last_phase_mask & bit == 0);
        }
        window.last_phase_mask = phase_mask;
        if open {
            // Add the terminal open-returning call before closing the interval.
            let window = self.current.take().unwrap();
            let wall = window.wall_ns();
            if window.outside_api_ns().is_none() {
                return Err("window API sum exceeds wall time");
            }
            self.count += 1;
            self.total_ns += wall;
            // Strict comparison preserves the earliest interval on ties.
            if self.winning.is_none() || wall > self.max_ns {
                self.max_ns = wall;
                self.winning = Some(window);
            }
        }
        Ok(())
    }
    pub fn is_open(&self) -> bool {
        self.current.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn open_return_includes_entire_single_call() {
        let mut windows = Windows::<2>::default();
        windows.observe(1, 10, 17, true, 1, [2, 3], 1).unwrap();
        let w = windows.winning.as_ref().unwrap();
        assert_eq!(
            (w.first_call, w.last_call, w.calls, w.api_ns, w.wall_ns()),
            (1, 1, 1, 7, 7)
        );
        assert_eq!(w.outside_api_ns(), Some(0));
        assert_eq!(w.timings, [2, 3]);
        assert!(windows.is_open());
    }
    #[test]
    fn closure_includes_gaps_zero_slice_poll_and_terminal_open_call() {
        let mut windows = Windows::<2>::default();
        windows.observe(1, 10, 15, false, 1, [2, 1], 1).unwrap();
        windows.observe(2, 20, 22, false, 0, [0, 1], 2).unwrap();
        assert_eq!(windows.count, 0);
        windows.observe(3, 30, 37, true, 1, [3, 4], 2).unwrap();
        let w = windows.winning.as_ref().unwrap();
        assert_eq!(
            (w.calls, w.zero_slice_calls, w.api_ns, w.wall_ns()),
            (3, 1, 14, 27)
        );
        assert_eq!(w.outside_api_ns(), Some(13));
        assert_eq!(w.timings, [5, 6]);
        assert_eq!(&w.phase_calls[..2], &[1, 2]);
        assert_eq!(&w.phase_entries[..2], &[1, 1]);
        assert_eq!(w.phase_mask_changes, 1);
        assert!(w.wall_ns() >= w.max_api_ns);
    }
    #[test]
    fn earliest_equal_window_wins_and_completion_is_counted() {
        let mut windows = Windows::<1>::default();
        windows.observe(1, 0, 5, true, 0, [1], 1).unwrap();
        windows.observe(2, 10, 15, true, 1, [2], 1).unwrap();
        assert_eq!(
            (windows.count, windows.total_ns, windows.max_ns),
            (2, 10, 5)
        );
        assert_eq!(windows.winning.as_ref().unwrap().first_call, 1);
        assert!(windows.is_open());
    }
    #[test]
    fn invalid_time_never_clamps_into_valid_accounting() {
        let mut windows = Windows::<0>::default();
        assert!(windows.observe(1, 5, 4, true, 1, [], 0).is_err());
        windows.observe(1, 5, 10, false, 1, [], 0).unwrap();
        assert!(windows.observe(2, 9, 15, true, 1, [], 0).is_err());
        assert!(windows.observe(3, 10, 15, true, 1, [], 0).is_err());
        let mut w = windows.current.take().unwrap();
        w.api_ns = w.wall_ns() + 1;
        assert_eq!(w.outside_api_ns(), None);
    }
}
