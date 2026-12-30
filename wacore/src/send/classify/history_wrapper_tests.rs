use super::*;

fn fp_wrapped(
    inner: wa::Message,
    wrap: fn(wa::message::FutureProofMessage) -> wa::Message,
) -> wa::Message {
    wrap({
        let mut proto = wa::message::FutureProofMessage::default();
        proto.message = waproto::protobuf::MessageField::some(inner);
        proto
    })
}

fn history_bundle() -> wa::Message {
    {
        let mut proto = wa::Message::default();
        proto.message_history_bundle = waproto::protobuf::MessageField::some(Default::default());
        proto
    }
}

fn history_notice() -> wa::Message {
    {
        let mut proto = wa::Message::default();
        proto.message_history_notice = waproto::protobuf::MessageField::some(Default::default());
        proto
    }
}

/// Every wrapper in [`for_each_fp_wrapper`] plus the non-`FutureProof`
/// carriers must trip history detection, singly and doubly nested.
/// The table mirrors the production traversal one entry per wrapper:
/// adding a wrapper to the macro without a row here leaves the new
/// traversal unproven, removing a row breaks the assertion below.
/// One table row per traversed wrapper: name plus a constructor that
/// nests a payload one level deep in that wrapper.
type WrapperCase = (&'static str, fn(wa::Message) -> wa::Message);

#[test]
fn every_wrapper_routes_history_detection() {
    let wrappers: &[WrapperCase] = &[
        ("ephemeral_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.ephemeral_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("view_once_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.view_once_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("view_once_message_v2", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.view_once_message_v2 = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("view_once_message_v2_extension", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.view_once_message_v2_extension = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("document_with_caption_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.document_with_caption_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("group_mentioned_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.group_mentioned_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("bot_invoke_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.bot_invoke_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("associated_child_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.associated_child_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("poll_creation_option_image_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.poll_creation_option_image_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("event_cover_image", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.event_cover_image = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("group_status_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.group_status_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("group_status_message_v2", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.group_status_message_v2 = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("group_status_mention_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.group_status_mention_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("status_add_yours", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.status_add_yours = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("status_mention_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.status_mention_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("question_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.question_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("question_reply_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.question_reply_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("spoiler_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.spoiler_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("lottie_sticker_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.lottie_sticker_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("audio_sticker_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.audio_sticker_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("limit_sharing_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.limit_sharing_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("newsletter_admin_profile_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.newsletter_admin_profile_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("newsletter_admin_profile_message_v2", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.newsletter_admin_profile_message_v2 =
                    waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("poll_creation_message_v4", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.poll_creation_message_v4 = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("bot_forwarded_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.bot_forwarded_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("edited_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.edited_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("bot_task_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.bot_task_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("newsletter_admin_profile_status_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.newsletter_admin_profile_status_message =
                    waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("bot_platform_registration_success_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.bot_platform_registration_success_message =
                    waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("newsletter_scheduled_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.newsletter_scheduled_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("bot_group_participant_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.bot_group_participant_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("acp2_setting_message", |m| {
            fp_wrapped(m, |w| {
                let mut proto = wa::Message::default();
                proto.acp2_setting_message = waproto::protobuf::MessageField::some(w);
                proto
            })
        }),
        ("device_sent_message", |m| {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.message = waproto::protobuf::MessageField::some(m);
                proto
            });
            proto
        }),
        ("comment_message", |m| {
            let mut proto = wa::Message::default();
            proto.comment_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::CommentMessage::default();
                proto.message = waproto::protobuf::MessageField::some(m);
                proto
            });
            proto
        }),
    ];
    assert_eq!(wrappers.len(), 34, "one row per traversed wrapper");
    for (name, wrap) in wrappers {
        for payload in [history_bundle(), history_notice()] {
            assert!(
                contains_group_history_payload(&wrap(payload.clone())),
                "{name} must trip history detection"
            );
            assert!(
                contains_group_history_payload(&wrap(wrap(payload))),
                "{name} doubly nested must trip history detection"
            );
        }
    }
    assert!(!contains_group_history_payload(&{
        let mut proto = wa::Message::default();
        proto.conversation = Some("plain".into());
        proto
    }));
}
