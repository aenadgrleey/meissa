//! What each client event of `schema/meissa.yaml` means to Machine. Only this
//! side chooses new IDs.
use crate::MachineInput;
use dialog_events::{DialogEvent, DialogId, Segment};
use uuid::Uuid;

pub fn create_dialog(agent: String) -> MachineInput {
    MachineInput::Dialog(Uuid::new_v4(), DialogEvent::Created(segment(agent)))
}

pub fn send(dialog: DialogId, text: String) -> MachineInput {
    MachineInput::Dialog(dialog, DialogEvent::Message(Uuid::new_v4(), text))
}

pub fn switch_agent(dialog: DialogId, agent: String) -> MachineInput {
    MachineInput::Dialog(dialog, DialogEvent::Switch(segment(agent)))
}

pub fn cancel(dialog: DialogId) -> MachineInput {
    MachineInput::Dialog(dialog, DialogEvent::Cancel)
}

pub fn retry(dialog: DialogId) -> MachineInput {
    MachineInput::Dialog(dialog, DialogEvent::Retry)
}

fn segment(agent: String) -> Segment {
    Segment {
        id: Uuid::new_v4(),
        agent,
    }
}
