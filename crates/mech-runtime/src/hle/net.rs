//! Network libraries, as on a console without a network connection.

use super::{Call, Library, sysutil::error};
use crate::{mem, once};

pub const NETCTL: Library = &[
    ("cellNetCtlInit", |_| 0),
    ("cellNetCtlTerm", |_| 0),
    ("cellNetCtlGetState", |c| {
        mem::w32(c.arg(0), 0); // disconnected
        0
    }),
    ("cellNetCtlGetInfo", |_| error(0x8013_0106)),
    ("cellNetCtlGetNatInfo", |_| error(0x8013_0106)),
    ("cellNetCtlAddHandler", |c| {
        mem::w32(c.arg(2), 0);
        0
    }),
    ("cellNetCtlDelHandler", |_| 0),
    ("cellNetCtlNetStartDialogLoadAsync", |_| {
        super::sysutil::post(0x801, 0);
        super::sysutil::post(0x802, 0);
        0
    }),
    ("cellNetCtlNetStartDialogUnloadAsync", |c| {
        mem::w32(c.arg(0) + 4, 0x8013_0190); // cancelled
        super::sysutil::post(0x803, 0);
        0
    }),
];

pub const NET: Library = &[
    ("sys_net_initialize_network_ex", |_| {
        once!("sockets are not there: the program runs as on a console without a network");
        0
    }),
    ("sys_net_finalize_network", |_| 0),
    ("sys_net_free_thread_context", |_| 0),
];

const OFFLINE: u32 = 0x8002_aa0c;
fn none(c: &mut Call) -> u64 {
    mem::w32(c.arg(0), 0);
    0
}
pub const NP: Library = &[
    ("sceNpManagerRegisterCallback", |_| 0),
    ("sceNpManagerUnregisterCallback", |_| 0),
    ("sceNpManagerGetStatus", |c| {
        mem::w32(c.arg(0), -1i32 as u32); // offline
        0
    }),
    ("sceNpManagerGetNpId", |_| error(OFFLINE)),
    ("sceNpManagerGetOnlineName", |_| error(OFFLINE)),
    ("sceNpBasicRegisterContextSensitiveHandler", |_| 0),
    ("sceNpBasicUnregisterHandler", |_| 0),
    ("sceNpLookupInit", |_| 0),
    ("sceNpLookupTerm", |_| 0),
    ("sceNpScoreInit", |_| 0),
    ("sceNpScoreTerm", |_| 0),
    // Without a network the console has no friends list and answers the rest with "offline".
    ("sceNpBasicGetFriendListEntryCount", none),
    ("sceNpBasicGetBlockListEntryCount", none),
    ("sceNpBasicGetMatchingInvitationEntryCount", none),
    ("sceNpManagerRequestTicket2", |_| error(OFFLINE)),
    ("sceNpManagerGetTicket", |_| error(OFFLINE)),
    ("sceNpManagerGetEntitlementIdList", |_| error(OFFLINE)),
    ("sceNpManagerGetEntitlementById", |_| error(OFFLINE)),
    ("sceNpManagerGetAvatarUrl", |_| error(OFFLINE)),
    ("sceNpManagerGetContentRatingFlag", |_| error(OFFLINE)),
    ("sceNpManagerGetChatRestrictionFlag", |_| error(OFFLINE)),
    ("sceNpManagerGetNetworkTime", |_| error(OFFLINE)),
    ("sceNpBasicGetFriendListEntry", |_| error(OFFLINE)),
    ("sceNpBasicGetBlockListEntry", |_| error(OFFLINE)),
    ("sceNpBasicSendMessageGui", |_| error(OFFLINE)),
    ("sceNpBasicRecvMessageCustom", |_| error(OFFLINE)),
    ("sceNpBasicRecvMessageAttachmentLoad", |_| error(OFFLINE)),
    ("sceNpBasicAddPlayersHistoryAsync", |_| error(OFFLINE)),
    ("sceNpScoreCreateTitleCtx", |_| error(OFFLINE)),
    ("sceNpLookupCreateTitleCtx", |_| error(OFFLINE)),
    ("sceNpSignalingCreateCtx", |_| error(OFFLINE)),
    ("sceNpProfileCallGui", |_| error(OFFLINE)),
];
pub const NP2: Library =
    &[("sceNp2Init", |_| 0), ("sceNp2Term", |_| 0), ("sceNpMatching2Init2", |_| 0), ("sceNpMatching2Term2", |_| 0)];
pub const COMMERCE: Library = &[("sceNpCommerce2Init", |_| 0)];
pub const SSL: Library = &[("cellSslInit", |_| 0), ("cellSslEnd", |_| 0)];
pub const HTTP: Library =
    &[("cellHttpInit", |_| 0), ("cellHttpEnd", |_| 0), ("cellHttpsInit", |_| 0), ("cellHttpsEnd", |_| 0)];
pub const USER: Library = &[
    ("cellUserInfoGetStat", |c| {
        // CellUserInfoUserStat: id, then a name of 64 bytes.
        mem::w32(c.arg(1), 1);
        mem::put_cstr(c.arg(1) + 4, 64, "Raven");
        0
    }),
    ("cellUserInfoGetList", |c| {
        // Up to 16 user numbers, their count, and the current user.
        mem::w32(c.arg(0), 1);
        if c.arg(1) != 0 {
            mem::bytes(c.arg(1), 64).fill(0);
            mem::w32(c.arg(1), 1);
        }
        if c.arg(2) != 0 {
            mem::w32(c.arg(2), 1);
        }
        0
    }),
];
