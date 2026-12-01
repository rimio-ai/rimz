use super::AgentContextRecord;

impl AgentContextRecord {
    pub(crate) fn apply_fixture(&mut self, mut next: Self, existed: bool) -> bool {
        if next.context.cost.is_none() {
            next.context.cost.clone_from(&self.context.cost);
        }
        if existed {
            next.spend_fold.clone_from(&self.spend_fold);
        }
        *self = next;
        true
    }
}
