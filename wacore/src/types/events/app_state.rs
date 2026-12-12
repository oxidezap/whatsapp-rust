use super::{
    ArchiveUpdate, ClearChatUpdate, ContactUpdate, DeleteChatUpdate, DeleteMessageForMeUpdate,
    Event, Jid, LockChatUpdate, MarkChatAsReadUpdate, MuteUpdate, PinUpdate, StarUpdate, Timestamp,
    UserStatusMuteUpdate, wa,
};

#[derive(Clone, Copy)]
pub struct AppStateEventContext {
    pub timestamp: Timestamp,
    pub action_timestamp: Option<Timestamp>,
    pub from_full_sync: bool,
}

macro_rules! chat_action {
    ($name:ident, $event:ident, $action:ident) => {
        #[inline(always)]
        pub fn $name(self, jid: Jid, action: Box<wa::sync_action_value::$action>) -> Event {
            Event::$event($event {
                jid,
                timestamp: self.timestamp,
                action_timestamp: self.action_timestamp,
                action,
                from_full_sync: self.from_full_sync,
            })
        }
    };
}

impl AppStateEventContext {
    chat_action!(mute, MuteUpdate, MuteAction);
    chat_action!(pin, PinUpdate, PinAction);
    chat_action!(archive, ArchiveUpdate, ArchiveChatAction);
    chat_action!(contact, ContactUpdate, ContactAction);
    chat_action!(mark_as_read, MarkChatAsReadUpdate, MarkChatAsReadAction);
    chat_action!(lock, LockChatUpdate, LockChatAction);

    #[inline(always)]
    pub fn star(
        self,
        jid: Jid,
        participant_jid: Option<Jid>,
        message_id: String,
        from_me: bool,
        action: Box<wa::sync_action_value::StarAction>,
    ) -> Event {
        Event::StarUpdate(StarUpdate {
            chat_jid: jid,
            timestamp: self.timestamp,
            action_timestamp: self.action_timestamp,
            from_full_sync: self.from_full_sync,
            participant_jid,
            message_id,
            from_me,
            action,
        })
    }

    #[inline(always)]
    pub fn delete_chat(
        self,
        jid: Jid,
        delete_media: bool,
        action: Box<wa::sync_action_value::DeleteChatAction>,
    ) -> Event {
        Event::DeleteChatUpdate(DeleteChatUpdate {
            jid,
            timestamp: self.timestamp,
            action_timestamp: self.action_timestamp,
            from_full_sync: self.from_full_sync,
            delete_media,
            action,
        })
    }

    #[inline(always)]
    pub fn clear_chat(
        self,
        jid: Jid,
        delete_starred: bool,
        delete_media: bool,
        action: Box<wa::sync_action_value::ClearChatAction>,
    ) -> Event {
        Event::ClearChatUpdate(ClearChatUpdate {
            jid,
            timestamp: self.timestamp,
            action_timestamp: self.action_timestamp,
            from_full_sync: self.from_full_sync,
            delete_starred,
            delete_media,
            action,
        })
    }

    #[inline(always)]
    pub fn mute_status(
        self,
        jid: Jid,
        muted: bool,
        action: Box<wa::sync_action_value::UserStatusMuteAction>,
    ) -> Event {
        Event::UserStatusMuteUpdate(UserStatusMuteUpdate {
            jid,
            timestamp: self.timestamp,
            action_timestamp: self.action_timestamp,
            from_full_sync: self.from_full_sync,
            muted,
            action,
        })
    }

    #[inline(always)]
    pub fn delete_message_for_me(
        self,
        jid: Jid,
        participant_jid: Option<Jid>,
        message_id: String,
        from_me: bool,
        action: Box<wa::sync_action_value::DeleteMessageForMeAction>,
    ) -> Event {
        Event::DeleteMessageForMeUpdate(DeleteMessageForMeUpdate {
            chat_jid: jid,
            timestamp: self.timestamp,
            action_timestamp: self.action_timestamp,
            from_full_sync: self.from_full_sync,
            participant_jid,
            message_id,
            from_me,
            action,
        })
    }
}
