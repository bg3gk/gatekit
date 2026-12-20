//! Device timestamps at the verified pre-Present boundary. Close every
//! disjoint query before returning control to the application.
use super::*;

#[derive(Default)]
pub(super) struct Timers {
    slots: Vec<Slot>,
    disabled: bool,
    lease: u64,
}
struct Slot {
    stamp: ID3D11Query,
    check: ID3D11Query,
    pending: Option<(timing::Mark, u64)>,
}
fn query(device: &ID3D11Device, kind: D3D11_QUERY) -> Option<ID3D11Query> {
    let mut query = None;
    unsafe {
        device
            .CreateQuery(
                &D3D11_QUERY_DESC {
                    Query: kind,
                    MiscFlags: 0,
                },
                Some(&mut query),
            )
            .ok()?;
    }
    query
}

fn read<T>(
    ctx: &ID3D11DeviceContext,
    query: &ID3D11Query,
    data: &mut T,
) -> windows::core::Result<bool> {
    let hr = unsafe {
        (ctx.vtable().GetData)(
            ctx.as_raw(),
            query.as_raw(),
            (data as *mut T).cast(),
            size_of::<T>() as u32,
            D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
        )
    };
    hr.ok()?;
    Ok(hr.0 != 1)
}

pub(super) struct CopyQueries {
    first: ID3D11Query,
    last: ID3D11Query,
    check: ID3D11Query,
    marker: Option<timing::Mark>,
}
impl CopyQueries {
    pub(super) fn new(device: &ID3D11Device) -> Option<Self> {
        Some(Self {
            first: query(device, D3D11_QUERY_TIMESTAMP)?,
            last: query(device, D3D11_QUERY_TIMESTAMP)?,
            check: query(device, D3D11_QUERY_TIMESTAMP_DISJOINT)?,
            marker: None,
        })
    }
    pub(super) fn begin(&mut self, ctx: &ID3D11DeviceContext, mark: timing::Mark) {
        self.marker = Some(mark);
        unsafe {
            ctx.Begin(&self.check);
            ctx.End(&self.first);
        }
    }
    pub(super) fn end(&self, ctx: &ID3D11DeviceContext) {
        unsafe {
            ctx.End(&self.last);
            ctx.End(&self.check);
        }
    }
    pub(super) fn complete(&mut self, ctx: &ID3D11DeviceContext, transfer: &Transfer) {
        let mut checks = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
        let mut ticks = [0u64; 2];
        // An unavailable diagnostic must not delay a ready staging texture.
        if let Some(mark) = self.marker.take()
            && read(ctx, &self.check, &mut checks).unwrap_or(false)
            && !checks.Disjoint.as_bool()
            && checks.Frequency != 0
            && read(ctx, &self.first, &mut ticks[0]).unwrap_or(false)
            && read(ctx, &self.last, &mut ticks[1]).unwrap_or(false)
        {
            mark.copy_ready(transfer, ticks, 64, 1e9 / checks.Frequency as f64);
        }
    }
}

impl Slot {
    fn new(device: &ID3D11Device) -> Option<Self> {
        Some(Self {
            stamp: query(device, D3D11_QUERY_TIMESTAMP)?,
            check: query(device, D3D11_QUERY_TIMESTAMP_DISJOINT)?,
            pending: None,
        })
    }
    fn complete(
        &mut self,
        ctx: &ID3D11DeviceContext,
        publisher: &Publisher,
        generation: u64,
        now: u64,
    ) -> windows::core::Result<()> {
        let Some((mark, frame)) = self.pending else {
            return Ok(());
        };
        let mut check = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
        let mut ticks = 0u64;
        if !read(ctx, &self.check, &mut check)? || !read(ctx, &self.stamp, &mut ticks)? {
            return Ok(());
        }
        if !check.Disjoint.as_bool() && check.Frequency > 0 {
            mark.ready(
                publisher,
                timing::GpuPoint {
                    generation,
                    frame,
                    ticks,
                    bits: 64,
                    period_ns: 1e9 / check.Frequency as f64,
                    observed: now,
                    stream: 1,
                },
            );
        }
        self.pending = None;
        Ok(())
    }
}

impl Timers {
    pub(super) fn sample(
        &mut self,
        device: &ID3D11Device,
        publisher: &Publisher,
        mark: timing::Mark,
        generation: u64,
        frame: u64,
    ) {
        if self.lease != mark.lease() {
            self.slots.clear();
            self.disabled = false;
            self.lease = mark.lease();
        }
        if self.disabled {
            return;
        }
        let Ok(ctx) = (unsafe { device.GetImmediateContext() }) else {
            self.disabled = true;
            return;
        };
        for slot in &mut self.slots {
            if slot.complete(&ctx, publisher, generation, frame).is_err() {
                self.disabled = true;
                return;
            }
        }
        let slot = if let Some(slot) = self.slots.iter_mut().find(|s| s.pending.is_none()) {
            slot
        } else if self.slots.len() >= 8 {
            return;
        } else {
            let Some(slot) = Slot::new(device) else {
                self.disabled = true;
                return;
            };
            self.slots.push(slot);
            self.slots.last_mut().unwrap()
        };
        unsafe {
            ctx.Begin(&slot.check);
            ctx.End(&slot.stamp);
            ctx.End(&slot.check);
        }
        slot.pending = Some((mark, frame));
    }
}
