//! One transport request per operation. The wire records and checks are
//! shared with the native input client.
use super::{Input, Transport, Ui};
use crate::inapi::{input::pad::checked_slot, ui::input_key, *};

async fn read<R: Reply>(client: impl Transport, key: u32, bytes: &[u8]) -> Result<R, Error> {
    decode(&client.request(key, bytes).await?)
}

async fn release<R: Reply + PartialEq>(
    client: impl Transport,
    key: u32,
    handle: R,
    bytes: &[u8],
) -> Result<(), Error> {
    let echo: R = read(client, key, bytes).await?;
    (echo == handle).then_some(()).ok_or(Error::Stale)
}

async fn submit<R: Reply>(
    client: impl Transport,
    key: u32,
    value: impl Record,
) -> Result<R, Error> {
    let bytes = super::request(client, key, value)
        .await
        .map_err(|_| Error::OutcomeUnknown)?;
    decode_fixed(&bytes).ok_or(Error::OutcomeUnknown)?
}

impl<T: Transport> Input<T> {
    /// Start observing the keyboard recipient, including virtual key edges.
    pub async fn watch(self) -> Result<KeyboardWatch, Error> {
        read(self.0, crate::INAPI_KEYBOARD_WATCH, &[]).await
    }

    /// Await the initial recipient or the next observed change.
    pub async fn next(self, watch: KeyboardWatch) -> Result<KeyboardState, Error> {
        read(self.0, crate::INAPI_KEYBOARD_NEXT, &watch.bytes()?).await
    }

    /// Release the keyboard watch without cancelling any keys.
    pub async fn stop(self, watch: KeyboardWatch) -> Result<(), Error> {
        release(self.0, crate::INAPI_KEYBOARD_STOP, watch, &watch.bytes()?).await
    }

    /// Press the modifiers in order, then the key. Release in reverse
    /// order unless held. An open Console can prevent delivery.
    pub async fn chord(
        self,
        state: KeyboardState,
        modifiers: &[Key],
        key: Key,
        hold: bool,
    ) -> Result<KeyTicket, Error> {
        submit(
            self.0,
            crate::INAPI_KEYBOARD_SUBMIT,
            KeyboardRequest::new(state, modifiers, key, hold)?,
        )
        .await
    }

    /// Press and release one key at the observed recipient.
    pub async fn tap(self, state: KeyboardState, key: Key) -> Result<KeyTicket, Error> {
        self.chord(state, &[], key, false).await
    }

    /// Press Left Shift and a non-modifier key. Optionally hold both.
    pub async fn shifted(
        self,
        state: KeyboardState,
        key: Key,
        hold: bool,
    ) -> Result<KeyTicket, Error> {
        self.chord(state, &[Key::LeftShift], key, hold).await
    }

    /// Hold until cancelled, context loss, task exit or the 30 second limit.
    pub async fn hold(self, state: KeyboardState, key: Key) -> Result<KeyTicket, Error> {
        self.chord(state, &[], key, true).await
    }

    /// Read the delivery state of this task's key or chord.
    pub async fn status(self, ticket: KeyTicket) -> Result<KeyStatus, Error> {
        decode_input_status(
            &self
                .0
                .request(crate::INAPI_KEYBOARD_STATUS, &ticket.bytes()?)
                .await?,
        )
    }

    /// Request release or withdraw a pending key. Check [Self::status] separately.
    pub async fn cancel(self, ticket: KeyTicket) -> Result<(), Error> {
        release(
            self.0,
            crate::INAPI_KEYBOARD_CANCEL,
            ticket,
            &ticket.bytes()?,
        )
        .await
    }

    /// Commit up to 128 UTF-8 bytes of printable text to the observed
    /// field. Check [Ui::input_status] and read the field independently.
    pub async fn text(self, focus: UiFocus, text: &str) -> Result<UiInputTicket, Error> {
        submit(
            self.0,
            crate::INAPI_KEYBOARD_TEXT,
            KeyboardText::new(focus, text)?,
        )
        .await
    }

    /// Read the virtual pointer in logical game window coordinates.
    pub async fn mouse(self) -> Result<MouseState, Error> {
        read(self.0, crate::INAPI_MOUSE_READ, &[]).await
    }

    /// Start observing the virtual pointer and recipient.
    pub async fn watch_mouse(self) -> Result<MouseWatch, Error> {
        read(self.0, crate::INAPI_MOUSE_WATCH, &[]).await
    }

    /// Await the first pointer sample or a change.
    pub async fn next_mouse(self, watch: MouseWatch) -> Result<MouseState, Error> {
        read(self.0, crate::INAPI_MOUSE_NEXT, &watch.bytes()?).await
    }

    /// Release this pointer watch and unread observations.
    pub async fn stop_mouse(self, watch: MouseWatch) -> Result<(), Error> {
        release(self.0, crate::INAPI_MOUSE_STOP, watch, &watch.bytes()?).await
    }

    /// Send 1 to 16 actions against one observation. After a resize
    /// obtain a new observation and recompute the points.
    pub async fn send_mouse(
        self,
        state: MouseState,
        actions: &[MouseAction],
    ) -> Result<MouseTicket, Error> {
        submit(
            self.0,
            crate::INAPI_MOUSE_SUBMIT,
            MouseRequest::new(state, actions)?,
        )
        .await
    }

    /// Read this task's gesture delivery state.
    pub async fn mouse_status(self, ticket: MouseTicket) -> Result<MouseStatus, Error> {
        decode_input_status(
            &self
                .0
                .request(crate::INAPI_MOUSE_STATUS, &ticket.bytes()?)
                .await?,
        )
    }

    /// Request cancellation or release of this task's held buttons.
    pub async fn cancel_mouse(self, ticket: MouseTicket) -> Result<(), Error> {
        release(self.0, crate::INAPI_MOUSE_CANCEL, ticket, &ticket.bytes()?).await
    }

    /// Read virtual slot 0 or 1. Check the observed player independently.
    pub async fn pad(self, slot: u8) -> Result<PadState, Error> {
        read::<PadState>(self.0, crate::INAPI_PAD_READ, &checked_slot(slot)?)
            .await?
            .for_slot(slot)
    }

    /// Observe a virtual slot before connecting or sending controls.
    pub async fn watch_pad(self, slot: u8) -> Result<PadWatch, Error> {
        let watch: PadWatch = read(self.0, crate::INAPI_PAD_WATCH, &checked_slot(slot)?).await?;
        (watch.slot == slot).then_some(watch).ok_or(Error::Stale)
    }

    /// Await the first sample of this slot or a change.
    pub async fn next_pad(self, watch: PadWatch) -> Result<PadState, Error> {
        read::<PadState>(self.0, crate::INAPI_PAD_NEXT, &watch.bytes()?)
            .await?
            .for_slot(watch.slot)
    }

    /// Stop observing a slot without disconnecting its controller.
    pub async fn stop_pad(self, watch: PadWatch) -> Result<(), Error> {
        release(self.0, crate::INAPI_PAD_STOP, watch, &watch.bytes()?).await
    }

    /// Submit once for the observed controller. Verify layout, player
    /// assignment and the intended action separately.
    pub async fn send_pad(self, state: PadState, action: PadAction) -> Result<PadTicket, Error> {
        let ticket: PadTicket = submit(
            self.0,
            crate::INAPI_PAD_SUBMIT,
            PadRequest::new(state, action)?,
        )
        .await?;
        (ticket.slot == state.slot)
            .then_some(ticket)
            .ok_or(Error::OutcomeUnknown)
    }

    /// Check delivery for this task on the ticket's original slot.
    pub async fn pad_status(self, ticket: PadTicket) -> Result<PadStatus, Error> {
        decode_input_status(
            &self
                .0
                .request(crate::INAPI_PAD_STATUS, &ticket.bytes()?)
                .await?,
        )
    }

    /// Request cancellation or release. Observe neutral independently.
    pub async fn cancel_pad(self, ticket: PadTicket) -> Result<(), Error> {
        release(self.0, crate::INAPI_PAD_CANCEL, ticket, &ticket.bytes()?).await
    }
}

impl<T: Transport> Ui<T> {
    /// Read the focus of the selected text box in a loaded world.
    pub async fn focus(self, key: UiKey) -> Result<UiFocus, Error> {
        let row: FocusRow = read(self.0, crate::INAPI_FOCUS_READ, &input_key(key)?).await?;
        row.focus().filter(|row| row.key == key).ok_or(Error::Stale)
    }

    /// Start observing the selected field before acting.
    pub async fn watch_focus(self, key: UiKey) -> Result<UiFocusWatch, Error> {
        read(self.0, crate::INAPI_FOCUS_WATCH, &input_key(key)?).await
    }

    /// Await the first field observation or the next change.
    pub async fn next_focus(self, watch: UiFocusWatch) -> Result<UiFocus, Error> {
        let row: FocusRow = read(self.0, crate::INAPI_FOCUS_NEXT, &watch.bytes()?).await?;
        row.focus().ok_or(Error::Unavailable)
    }

    /// Stop observing this field and discard unread observations.
    pub async fn stop_focus(self, watch: UiFocusWatch) -> Result<(), Error> {
        release(self.0, crate::INAPI_FOCUS_STOP, watch, &watch.bytes()?).await
    }

    /// Send the requested input only while this exact field retains focus.
    pub async fn input(self, expected: UiFocus, action: UiInput) -> Result<UiInputTicket, Error> {
        submit(
            self.0,
            crate::INAPI_INPUT_SUBMIT,
            UiInputRequest::new(expected, action)?,
        )
        .await
    }

    /// Check dispatch of a field action or text commit.
    pub async fn input_status(self, ticket: UiInputTicket) -> Result<UiDispatch, Error> {
        UiDispatch::decode(
            &self
                .0
                .request(crate::INAPI_INPUT_STATUS, &ticket.bytes()?)
                .await?,
        )
    }

    /// Withdraw pending field input. Never repeat an uncertain write.
    pub async fn cancel_input(self, ticket: UiInputTicket) -> Result<(), Error> {
        release(self.0, crate::INAPI_INPUT_CANCEL, ticket, &ticket.bytes()?).await
    }
}
