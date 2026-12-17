use crate::{
    blocks_cache::BlocksCache, config::Config, hyprland::HyprlandInfoProvider,
    status_cmd::StatusCmd,
};

use wayrs_utils::shm_alloc::ShmAlloc;

pub struct SharedState {
    pub shm: ShmAlloc,
    pub config: Config,
    pub status_cmd: Option<StatusCmd>,
    pub blocks_cache: BlocksCache,
    pub wm_info_provider: HyprlandInfoProvider,
}
