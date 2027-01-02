#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuthorityPhase {
    #[default]
    Idle,
    OpeningRead,
    OpeningControl,
    ActiveRead,
    ActiveControl,
    Retiring,
    Lost,
    Stopped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CapabilityClass {
    #[default]
    None,
    ReadOnly,
    ScreenCastOnly,
    PartialInput,
    FullControl,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewIncarnation {
    #[default]
    None,
    V1,
    V2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantCorrelation {
    pub req_id: u64,
    pub grant_gen: u64,
    pub monitors: Vec<String>,
    pub device_gen: u64,
    pub topology_gen: u64,
    pub target_gen: u64,
}

impl GrantCorrelation {
    fn single(&self) -> bool {
        matches!(&self.monitors[..], [id] if !id.trim().is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthorityEvent {
    OpenRead(GrantCorrelation),
    OpenControl(GrantCorrelation),
    OpeningCancel,
    GrantRead(GrantCorrelation),
    GrantControl(GrantCorrelation),
    GrantScreencastOnly(GrantCorrelation),
    GrantPartialInput(GrantCorrelation),
    DowngradePartial,
    TargetAction(ViewIncarnation),
    DeliverCurrent(ViewIncarnation),
    SaveCombinedToken,
    LoadReadContinuation(GrantCorrelation),
    BeginRetire,
    RetireAck(GrantCorrelation),
    RetireFail,
    RestoreRead(GrantCorrelation),
    CaptureBindFresh,
    ScreenLock,
    ScreenUnlock,
    ExplicitStop,
    RetryLost,
    ResetDegraded,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayAuthority {
    phase: AuthorityPhase,
    capability: CapabilityClass,
    view: ViewIncarnation,
    pending: Option<GrantCorrelation>,
    continuation: Option<GrantCorrelation>,
}

impl DisplayAuthority {
    pub fn state(&self) -> (AuthorityPhase, CapabilityClass, ViewIncarnation) {
        (self.phase, self.capability, self.view)
    }

    pub fn continuation(&self) -> Option<&GrantCorrelation> {
        self.continuation.as_ref()
    }

    fn open(&mut self, phase: AuthorityPhase, expected: GrantCorrelation) {
        self.phase = phase;
        self.pending = Some(expected);
        self.capability = CapabilityClass::None;
    }

    fn grant(&mut self, phase: AuthorityPhase, cap: CapabilityClass) {
        self.pending = None;
        self.phase = phase;
        self.capability = cap;
        self.view = ViewIncarnation::V1;
    }

    pub fn step(&mut self, event: AuthorityEvent) -> bool {
        use AuthorityEvent::*;
        use AuthorityPhase::*;
        use CapabilityClass::{FullControl, PartialInput, ReadOnly, ScreenCastOnly};
        use ViewIncarnation::{V1, V2};
        let clean_idle = self.phase == Idle
            && self.capability == CapabilityClass::None
            && self.view == ViewIncarnation::None
            && self.continuation.is_none()
            && self.pending.is_none();
        match (self.phase, event) {
            (Stopped, _) | (_, SaveCombinedToken) => return false,
            (_, ScreenLock | ExplicitStop) => {
                *self = Self {
                    phase: Stopped,
                    ..Self::default()
                }
            }
            (_, ScreenUnlock) => {}
            (Idle, OpenRead(g)) if clean_idle && g.single() => self.open(OpeningRead, g),
            (Idle, OpenControl(g)) if clean_idle && g.single() => self.open(OpeningControl, g),
            (OpeningRead | OpeningControl, OpeningCancel) => {
                self.phase = Lost;
                self.pending = None;
            }
            (OpeningRead, GrantRead(g)) if self.pending.as_ref() == Some(&g) => {
                self.grant(ActiveRead, ReadOnly)
            }
            (OpeningControl, GrantControl(g)) if self.pending.as_ref() == Some(&g) => {
                self.grant(ActiveControl, FullControl)
            }
            (OpeningControl, GrantScreencastOnly(g)) if self.pending.as_ref() == Some(&g) => {
                self.grant(ActiveRead, ScreenCastOnly)
            }
            (OpeningControl, GrantPartialInput(g)) if self.pending.as_ref() == Some(&g) => {
                self.grant(ActiveRead, PartialInput)
            }
            (ActiveControl, DowngradePartial)
                if self.capability == FullControl && self.view != ViewIncarnation::None =>
            {
                self.phase = ActiveRead;
                self.capability = PartialInput;
                self.view = ViewIncarnation::None;
            }
            (ActiveControl, TargetAction(v))
                if self.capability == FullControl
                    && v != ViewIncarnation::None
                    && v == self.view => {}
            (ActiveRead | ActiveControl, DeliverCurrent(v))
                if v != ViewIncarnation::None && v == self.view => {}
            (Idle, LoadReadContinuation(g)) if clean_idle && g.single() => {
                self.continuation = Some(g)
            }
            (Idle, BeginRetire) if self.continuation.is_some() => self.phase = Retiring,
            (Retiring, RetireAck(g)) if self.continuation.as_ref() == Some(&g) => {
                self.continuation = None;
                self.capability = ReadOnly;
            }
            (Retiring, RetireFail) if self.continuation.is_some() => self.phase = Lost,
            (Retiring, RestoreRead(g))
                if self.capability == ReadOnly && self.continuation.is_none() && g.single() =>
            {
                self.open(OpeningRead, g)
            }
            (ActiveRead | ActiveControl, CaptureBindFresh)
                if self.view != ViewIncarnation::None =>
            {
                self.view = if self.view == V1 { V2 } else { V1 }
            }
            (Lost, RetryLost) => self.phase = Idle,
            (ActiveRead, ResetDegraded)
                if matches!(self.capability, ScreenCastOnly | PartialInput) =>
            {
                *self = Self::default()
            }
            _ => return false,
        }
        true
    }
}
