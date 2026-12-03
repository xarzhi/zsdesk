//! 「在文件夹中显示」的后半段：命令行上只有文件夹，要选中的文件由系统另外交给
//! 我们登记的 shell 窗口（见 `zsdesk_windows::shell_window`）。这里把那条路径
//! 变成「打开这个文件夹并选中它」，交给已经在运行、或者刚刚打开的窗口。
//!
//! 只有通过注册的 `open` 动词进来的那次启动才做这件事：那条路是系统唯一会
//! 回话的地方，手工打开一个文件夹时不会有第二句话，等待只是白等。

use std::{path::Path, thread::JoinHandle, time::{Duration, Instant}};

/// 系统最多给这么久把文件交过来：实测登记后几十毫秒就到，慢机器上留足余量。
/// 这个等待只发生在转发给主窗口之后的那次启动里，普通地双击一个文件夹也要
/// 陪它等完——所以不取参考实现里的四秒。
const WAIT: Duration = Duration::from_secs(3);
/// 窗口可能还没建好（本次启动自己开窗的情形），这段时间里一直重试投递。
const DELIVER: Duration = Duration::from_secs(6);

/// 一次尚未结束的等待。进程若在主窗口之前退出，必须等它收尾，否则系统手里的
/// 对象随进程消失，调用方只会看到超时。
pub(crate) struct Pending(Option<JoinHandle<()>>);

impl Pending {
    /// 等这次等待自己结束（最多 `WAIT` 加上投递时间）。
    pub(crate) fn finish(self) {
        if let Some(handle) = self.0 {
            let _ = handle.join();
        }
    }
}

/// 为一次「打开文件夹」的启动登记 shell 窗口：系统若随后指出要选中哪个文件，
/// 就把它送到这个配置的窗口去。
pub(crate) fn arm(profile: &Path, folder: &Path) -> Option<Pending> {
    // 没有接管文件夹的 open 动词时，系统不会走我们这条路，也就不必登记。
    if !crate::explorer_forwarder::owns_integration(profile) || !folder.is_dir() {
        return None;
    }
    let profile = profile.to_path_buf();
    let folder = folder.to_path_buf();
    let handle = std::thread::spawn(move || {
        let Some(picked) = zsdesk_windows::shell_window::wait_for_select(&folder, WAIT) else { return };
        let Some(parent) = picked.parent() else { return };
        // 这一族请求带的是完整路径（接收端会核对父目录），不是文件名。
        let Some(packet) = crate::reveal::encode(parent, &[picked.clone()]) else { return };
        crate::explorer_forwarder::log(&profile, serde_json::json!({"event":"shell_select","folder":parent,"file":picked}));
        let deadline = Instant::now() + DELIVER;
        while Instant::now() < deadline {
            if crate::explorer_forwarder::reveal_packet(&profile, &packet) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    Some(Pending(Some(handle)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_folder_launch_without_our_verb_arms_nothing() {
        // 没有接管 open 动词（或目标不是目录）时不该登记：等待会让启动多活几秒
        assert!(arm(Path::new("C:\\nope\\profile\\explorer-session.json"), Path::new("Z:\\__missing__")).is_none());
    }
}
