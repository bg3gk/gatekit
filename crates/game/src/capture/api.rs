//! Acknowledgement and bounded asynchronous publication for the session.
use super::*;

#[derive(Clone)]
pub struct Session(pub(super) Arc<Service>);
pub enum Request {
    Shot(Options),
    Series(Series),
    Gif(Gif),
}

impl From<gatekit_session::capture::Request> for Request {
    fn from(request: gatekit_session::capture::Request) -> Self {
        use gatekit_session::capture::Request as Frame;
        let options = |size| Options {
            size,
            ..Options::default()
        };
        match request {
            Frame::Shot(size) => Self::Shot(options(size)),
            Frame::Gif {
                size,
                duration,
                fps,
            } => Self::Gif(Gif {
                options: options(size),
                duration,
                fps,
            }),
            Frame::Series {
                size,
                interval,
                duration,
                count,
                gif,
            } => Self::Series(Series {
                options: options(size),
                interval,
                duration,
                count,
                gif,
            }),
        }
    }
}

impl Session {
    pub fn open(root: &Path, session: &str, pid: u32) -> io::Result<Self> {
        Service::open(root, session, pid).map(Self)
    }

    /// Acceptance reserves bounded worker capacity. Sampling and durable
    /// publication happen independently of the submitting caller.
    pub fn submit(&self, request: Request, selection: Selection) -> io::Result<Ticket> {
        self.submit_observed(request, selection, None)
    }
    pub(super) fn submit_observed(
        &self,
        request: Request,
        selection: Selection,
        event: Option<Event>,
    ) -> io::Result<Ticket> {
        if selection.event.is_some() != event.is_some()
            || !selection.layers.is_empty()
            || event.is_some() && !matches!(request, Request::Shot(_))
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This source cannot verify the requested event or isolated layers",
            ));
        }
        let service = self.0.clone();
        let permit = service.reserve(!matches!(request, Request::Shot(_)))?;
        let (tx, result) = mpsc::sync_channel(1);
        let ticket = Ticket::accepted(unique(), result);
        thread::Builder::new()
            .name("capture-output".into())
            .spawn(move || {
                let value = match request {
                    Request::Shot(opts) => single(&service, &opts, &selection, event)
                        .and_then(|v| serde_json::to_value(v).map_err(io::Error::other)),
                    Request::Series(opts) => sequence(&service, &opts, &selection)
                        .and_then(|v| serde_json::to_value(v).map_err(io::Error::other)),
                    Request::Gif(opts) => clip(&service, opts, &selection),
                };
                drop(permit);
                let _ = tx.send(value);
            })?;
        Ok(ticket)
    }
    pub fn shot(&self, opts: &Options) -> io::Result<Shot> {
        let _permit = self.0.reserve(false)?;
        single(&self.0, opts, &Selection::default(), None)
    }
    pub fn series(&self, opts: &Series) -> io::Result<Recording> {
        let _permit = self.0.reserve(true)?;
        sequence(&self.0, opts, &Selection::default())
    }
    pub fn gif(&self, opts: Gif) -> io::Result<Value> {
        let _permit = self.0.reserve(true)?;
        clip(&self.0, opts, &Selection::default())
    }
}
