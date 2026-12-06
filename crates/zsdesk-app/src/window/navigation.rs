use super::*;

/// A "show this item in its folder" request. The folder reports that it
/// finished navigating before a large folder has enumerated its items, and
/// selecting an item the view does not hold yet does nothing at all — no
/// highlight and no scrolling. The request is therefore confirmed against the
/// view and retried on a timer instead of being applied once and dropped.
pub(super) struct PendingReveal {
    folder: Option<std::path::PathBuf>,
    names: Vec<std::ffi::OsString>,
    tries: u8,
    deadline: std::time::Instant,
}
const REVEAL_TRIES:u8=20;
const REVEAL_INTERVAL_MS:u32=100;
/// Waiting for a navigation to finish does not consume an attempt, so the
/// deadline keeps a stuck folder from retrying forever.
const REVEAL_TIMEOUT:std::time::Duration=std::time::Duration::from_secs(4);

#[derive(Clone)]
pub(super) struct NavigationRequest {
    pub tab:ExplorerTab,
    /// Started by clicking the navigation tree: the tree already shows the
    /// user's choice and is left alone when the folder opens.
    pub from_tree:bool,
}
impl NavigationRequest { pub(super) fn new(tab:ExplorerTab)->Self {Self{tab,from_tree:false}} }

impl WindowState {
    pub(super) fn navigation_auto_expand(&self)->bool {
        self.session.ui.navigation_auto_expand.unwrap_or_else(NamespaceTreeHost::system_auto_expand)
    }
    /// Selects an item of the folder that is on screen and scrolls it into
    /// view, retrying while the view is still enumerating.
    pub(super) fn reveal_items(&mut self, names: Vec<std::ffi::OsString>) {
        if names.is_empty() { return; }
        let folder=self.current_location().as_path().map(std::path::Path::to_path_buf);
        self.launch_selection=None;
        self.launch_selections.clear();
        self.reveal=Some(PendingReveal{folder,names,tries:0,deadline:std::time::Instant::now()+REVEAL_TIMEOUT});
        self.poll_reveal();
    }
    pub(super) fn poll_reveal(&mut self) {
        let Some(mut pending)=self.reveal.take() else {return;};
        // The user may have moved on; a stale request must not pull another
        // folder's selection around.
        let current=self.current_location().as_path().map(std::path::Path::to_path_buf);
        let same= match (pending.folder.as_deref(),current.as_deref()) {
            (Some(folder),Some(current))=>crate::explorer_forwarder::same_path(current,folder),
            (None,None)=>true,
            _=>false,
        };
        if !same {let _=unsafe {KillTimer(Some(self.hwnd),TIMER_REVEAL)};return;}
        // The view that will hold the items does not exist until the folder
        // finishes navigating; wait for it instead of selecting into the old one.
        if self.pending.is_some()||self.queued.is_some()||self.browser.is_none() {
            if std::time::Instant::now()<pending.deadline {self.reveal=Some(pending);unsafe {SetTimer(Some(self.hwnd),TIMER_REVEAL,REVEAL_INTERVAL_MS,None)};}
            return;
        }
        // The drawn list is what the user sees, and the Shell view behind it is
        // hidden: selecting in the Shell would move no highlight on screen and
        // leave whatever the previous navigation had selected looking like the
        // answer. The rows own the selection in this mode, so the request is
        // applied there instead, once the listing holds the item.
        if self.custom_view {
            let names: Vec<String> = pending.names.iter()
                .map(|name| name.to_string_lossy().into_owned()).collect();
            if self.file_view.select_names(&names) {
                // The Shell still has to agree: the browser that asked for this
                // reveal verifies the selection through it before it stops
                // re-sending the request.
                self.mirror_selection(&names);
                // Middle of the pane, not the bottom edge: this list was opened
                // by another program to show one item, and the item is what the
                // user's eye has to land on.
                self.file_view.centre_focus(self.dpi);
                self.invalidate_rect(self.layout.browser);
                self.refresh_status();
                let _=unsafe {KillTimer(Some(self.hwnd),TIMER_REVEAL)};
                return;
            }
            // The rows on screen are older than the request whenever the item
            // was created after this folder was listed — a download that just
            // finished is the usual case, and then "show in folder" has nothing
            // to highlight. Re-read the folder once instead of giving up; the
            // listing calls back into this poll as soon as its rows arrive.
            if pending.tries==0 && pending.folder.as_ref().is_some_and(|folder|
                pending.names.iter().all(|name|folder.join(name).exists())) {
                self.reload_file_view();
            }
        } else {
            let confirmed=self.browser.as_ref().is_some_and(|browser|browser.reveal_children(&pending.names).unwrap_or(false));
            if confirmed {let _=unsafe {KillTimer(Some(self.hwnd),TIMER_REVEAL)};return;}
        }
        pending.tries=pending.tries.saturating_add(1);
        if pending.tries<REVEAL_TRIES&&std::time::Instant::now()<pending.deadline {
            self.reveal=Some(pending);unsafe {SetTimer(Some(self.hwnd),TIMER_REVEAL,REVEAL_INTERVAL_MS,None)};
        }
        else {let _=unsafe {KillTimer(Some(self.hwnd),TIMER_REVEAL)};self.show_message("无法定位到该项目，文件夹可能已改变".into());}
    }
    pub(super) unsafe fn open_requested(&mut self,request:crate::instance::OpenRequest){
        // A login start leaves its window hidden. The first folder that arrives
        // is what the user asked for, so this window takes it over: otherwise
        // the copy stays invisible for the whole session and the visible window
        // would be a second one.
        if self.silent {
            self.silent=false;
            if self.session.ui.open_mode.single_tab() {
                self.session.tabs.truncate(1);
                self.session.active_tab=0;
            }
            unsafe {crate::instance::activate(self.hwnd);}
            // A restored session often already shows the requested folder.
            // Navigating to the folder it is on is refused by the tab, so
            // asking for a navigation here would silently drop the selection.
            if self.session.active_tab().current()==&request.location {
                let names=revealed_names(request);
                unsafe {self.reveal_items(names);}
                return;
            }
            self.launch_selection=request.selection;
            self.launch_selections=request.selections;
            unsafe {self.navigate_to(request.location);}
            return;
        }
        if self.pending.is_some(){
            if self.open_requests.len()<32{self.open_requests.push_back(request);}
            return;
        }
        let index=self.session.tabs.iter().position(|t|t.current()==&request.location);
        if index==Some(self.session.active_tab){
            unsafe {crate::instance::activate(self.hwnd);}
            let names=revealed_names(request);
            unsafe {self.reveal_items(names);}
            return;
        }
        if self.session.ui.open_mode.single_tab() {
            // One tab per window: a request for another folder opens its own
            // window instead of replacing this window's folder.
            let selection=request.selection.or_else(||request.selections.first().cloned());
            self.open_in_new_window(request.location,selection);
            return;
        }
        self.launch_selection=request.selection;
        self.launch_selections=request.selections;
        if let Some(index)=index {unsafe {self.select_tab(index);}}
        else {unsafe {self.new_tab(request.location);}}
    }
    pub(super) unsafe fn capture_active(&mut self) {
        if self.pending.is_some() {return;}
        let Some(id)=self.shown_tab else {return;};
        let snapshot=self.browser.as_ref().and_then(|b|unsafe {b.capture_view()});
        if let Some(tab)=self.session.tabs.iter_mut().find(|t|t.id==id) {tab.view=snapshot;}
    }
    pub(super) unsafe fn request_navigation(&mut self,request:NavigationRequest) {
        self.end_address_edit();
        if self.pending.is_some() {self.queued=Some(request);return;}
        if !self.session.tabs.iter().any(|t|t.id==request.tab.id) {return;}
        let target=request.tab.current().clone();
        self.pending=Some(request);
        self.publish_listary_folder();
        // Invalidate the old query before clearing/replacing its native view.
        self.cancel_fast_search();
        let global=matches!(&target,ShellLocation::Search{..});
        if global && self.browser_role==BrowserRole::Ordinary{
            if let Err(error)=self.reset_browser_host(){self.show_message(format!("无法创建搜索结果视图：{error}"));unsafe{self.navigation_failed();}return;}
        }
        self.browser_role=if global{BrowserRole::Results}else{BrowserRole::Ordinary};
        let result=self.browser.as_ref().map(|b|unsafe {b.navigate(&target)});
        if !matches!(result,Some(Ok(()))) {unsafe {self.navigation_failed();}return;}
        unsafe {self.update_address();}
    }
    pub(super) unsafe fn navigate_current(&mut self) {
        let request=NavigationRequest::new(self.session.active_tab().clone());
        unsafe {self.request_navigation(request);}
    }
    pub(super) unsafe fn navigate_to(&mut self,location:ShellLocation) {
        unsafe {self.navigate_active(location,false);}
    }
    /// Opens a folder clicked in the navigation tree in the active tab.
    pub(super) unsafe fn navigate_from_tree(&mut self,location:ShellLocation) {
        unsafe {self.navigate_active(location,true);}
    }
    unsafe fn navigate_active(&mut self,location:ShellLocation,from_tree:bool) {
        unsafe {self.capture_active();}
        let mut tab=self.session.active_tab().clone();
        if tab.navigate(location) {unsafe {self.request_navigation(NavigationRequest{tab,from_tree});}}
    }
    pub(super) unsafe fn navigation_completed(&mut self,location:ShellLocation) {
        let completed_request=self.pending.is_some();
        let completed_tab = self.pending.as_ref().map(|request| request.tab.id).or(self.shown_tab);
        let active_completion = completed_tab == Some(self.session.active_tab().id);
        let location=self.pending.as_ref().map(|p|p.tab.current()).filter(|l|matches!(l,ShellLocation::Search{..})).cloned().unwrap_or(location);
        let to_search=matches!(&location,ShellLocation::Search{..}) || self.pending.as_ref().is_some_and(|p|Some(p.tab.current())==self.search_result.as_ref());
        if to_search {
            if active_completion { self.search_result=Some(location.clone()); }
            if completed_request {
                if let ShellLocation::Search { scope, .. } = &location {
                    let tab = self.pending.as_ref().map_or(self.session.active_tab().id, |request| request.tab.id);
                    let leaving = self.queued.as_ref().is_some_and(|request| request.tab.id == tab && !matches!(request.tab.current(), ShellLocation::Search { .. }));
                    if !leaving {
                        let origin = self.session.tabs.iter().find(|candidate| candidate.id == tab)
                            .map(|candidate| candidate.current().clone()).filter(|current| !matches!(current, ShellLocation::Search { .. }))
                            .unwrap_or_else(|| scope.clone().map(ShellLocation::Path).unwrap_or(ShellLocation::ThisPc));
                        let controls = self.search_panel.tabs.entry(tab).or_default();
                        controls.scope = scope.clone();
                        controls.origin.get_or_insert(origin);
                        if active_completion { self.search_panel.open = true; }
                    }
                }
            }
            if active_completion {
                self.search_scope = self.search_controls().origin;
                if self.queued.is_none() && unsafe{GetFocus()}!=self.search_edit {
                    if let ShellLocation::Search{query,..}=&location {
                        self.search_controls_mut().draft = Some(query.clone());
                        let _=unsafe{SetWindowTextW(self.search_edit,PCWSTR(wide(query).as_ptr()))};
                    }
                }
            }
        }
        else if self.pending.is_some() && active_completion {
            // Leaving the results: forget the scope and clear the box (unless typing).
            self.search_scope=None; self.search_result=None;
            self.search_controls_mut().origin = None;
            if unsafe {GetFocus()}!=self.search_edit {
                self.search_controls_mut().draft = Some(String::new());
                let _=unsafe {SetWindowTextW(self.search_edit,PCWSTR::null())};
            }
        }
        let mut from_tree=false;
        if let Some(mut request)=self.pending.take() {
            from_tree=request.from_tree;
            request.tab.replace_current(location);
            if let Some(index)=self.session.tabs.iter().position(|t|t.id==request.tab.id) {
                self.shown_tab=Some(request.tab.id);
                self.session.tabs[index]=request.tab;
                if self.queued.is_none() {
                    if let (Some(browser),Some(view))=(&self.browser,&self.session.tabs[index].view) {
                        unsafe {browser.restore_view(view);}
                    }
                    let names=if self.launch_selections.is_empty(){std::mem::take(&mut self.launch_selection).into_iter().collect()}
                        else {std::mem::take(&mut self.launch_selections)};
                    unsafe {self.reveal_items(names);}
                }
            } else {self.shown_tab=None;}
        } else if let Some(id)=self.shown_tab {
            if let Some(tab)=self.session.tabs.iter_mut().find(|t|t.id==id) {tab.navigate(location);}
        }
        if self.queued.is_none() && self.shown_tab!=Some(self.session.active_tab().id) {
            self.queued=Some(NavigationRequest::new(self.session.active_tab().clone()));
        }
        self.save();
        unsafe {self.rebuild_tabs();}
        if self.queued.is_none() {
            let current=self.current_location().clone();
            // Like Explorer, the tree and the file view sync differently: a tree
            // click keeps the clicked row; any other navigation never opens
            // tree branches unless "展开到打开的文件夹" is on.
            if !matches!(&current,ShellLocation::Search{..}){if let Some(tree)=self.tree.as_ref().filter(|_|self.session.ui.show_tree) {
                if from_tree {unsafe {tree.adopt_location(&current);}} else {unsafe {tree.select_location_with_policy(&current,self.navigation_auto_expand());}}
            }}
            self.theme_children();
            self.refresh_status();
            if completed_request{if let ShellLocation::Search{query,..}=&current{self.start_fast_search(query);}}
            self.relayout();self.position_children();
            // The self-drawn list follows the shown folder, and the Shell view
            // behind it has to stay hidden or its own rows paint over ours.
            self.sync_file_view();
        }
        if let Some(request)=self.queued.take() {unsafe {self.request_navigation(request);}}
        else if let Some(request)=self.open_requests.pop_front(){unsafe {self.open_requested(request);}}
    }
    pub(super) unsafe fn navigation_failed(&mut self) {
        self.cancel_fast_search();self.browser_role=BrowserRole::Ordinary;
        self.launch_selection=None;
        self.launch_selections.clear();
        self.reveal=None;
        let _=unsafe {KillTimer(Some(self.hwnd),TIMER_REVEAL)};
        let failed=self.pending.take().map(|p|p.tab.current().address()).unwrap_or_default();
        self.show_message(format!("无法打开：{failed}"));
        if self.queued.is_none() {
            if let Some(index)=self.session.tabs.iter().position(|t|Some(t.id)==self.shown_tab) {self.session.active_tab=index;}
        }
        unsafe {self.rebuild_tabs();}
        if let Some(request)=self.queued.take() {unsafe {self.request_navigation(request);}}
        else if let Some(request)=self.open_requests.pop_front(){unsafe {self.open_requested(request);}}
    }
    pub(super) unsafe fn new_tab(&mut self,location:ShellLocation) {
        if self.session.ui.open_mode.single_tab() {
            // One tab per window: the location opens in a new window.
            self.open_in_new_window(location,None);
            return;
        }
        unsafe {self.capture_active();}
        let id=self.session.take_id();
        self.session.tabs.push(ExplorerTab::new(id,location));
        self.session.active_tab=self.session.tabs.len()-1;
        unsafe {self.rebuild_tabs();self.navigate_current();}
    }
    /// True when this window can take a tab dragged in from another window. A
    /// window showing one folder takes it too and grows a tab strip: that is
    /// how two single-tab windows merge into one.
    pub(super) fn can_take_tab(&self)->bool { true }
    /// Inserts a tab dragged here from another window. Its history travels with
    /// it, so back and forward still lead where they did in the source window.
    pub(super) unsafe fn add_transferred_tab(&mut self,transfer:super::tab_transfer::Transfer) {
        if !self.can_take_tab(){return;}
        unsafe {self.capture_active();}
        let mut tab=transfer.tab;
        tab.id=self.session.take_id();
        // The tab is shown at this window's size; the source view state (column
        // widths, scroll offset) would not match it.
        tab.view=None;
        let index=transfer.at.and_then(|(x,y)|{
            let mut client=POINT{x,y};
            let _=unsafe {ScreenToClient(self.hwnd,&mut client)};
            self.layout.tab_drag_target(client.x,client.y)
        }).unwrap_or(self.session.tabs.len()).min(self.session.tabs.len());
        self.session.tabs.insert(index,tab);
        self.session.active_tab=index;
        unsafe {self.rebuild_tabs();self.navigate_current();}
        // The pointer is still over this window; it becomes the active one like
        // a browser tab dropped into another window would.
        let _=unsafe {SetForegroundWindow(self.hwnd)};
    }
    pub(super) unsafe fn select_tab(&mut self,index:usize) {
        if index>=self.session.tabs.len() || index==self.session.active_tab {return;}
        self.end_address_edit();
        unsafe {self.capture_active();}
        self.session.active_tab=index;
        unsafe {self.rebuild_tabs();self.navigate_current();}
    }
    pub(super) unsafe fn close_tab(&mut self,index:usize) {
        if self.session.ui.open_mode.single_tab() {
            // The only tab is the window.
            let _=unsafe{PostMessageW(Some(self.hwnd),WM_CLOSE,WPARAM(0),LPARAM(0))};
            return;
        }
        if index>=self.session.tabs.len() {return;}
        unsafe {self.capture_active();}
        let active_id=self.session.active_tab().id;
        let removed=self.session.tabs.remove(index);
        self.closed_tabs.push(removed.clone());
        if self.closed_tabs.len()>20 {self.closed_tabs.remove(0);}
        if self.session.tabs.is_empty() {
            let id=self.session.take_id();self.session.tabs.push(ExplorerTab::new(id,ShellLocation::ThisPc));
        }
        self.session.active_tab=self.session.tabs.iter().position(|t|t.id==active_id).unwrap_or(index.min(self.session.tabs.len()-1));
        if self.queued.as_ref().map(|r|r.tab.id)==Some(removed.id) {self.queued=None;}
        unsafe {self.rebuild_tabs();}
        if removed.id==active_id {unsafe {self.navigate_current();}}
        self.save();
    }
    pub(super) unsafe fn reopen_tab(&mut self) {
        if self.session.ui.open_mode.single_tab() {
            if let Some(tab)=self.closed_tabs.pop() {let location=tab.current().clone();self.open_in_new_window(location,None);}
            return;
        }
        if let Some(mut tab)=self.closed_tabs.pop() {
            unsafe {self.capture_active();}
            tab.id=self.session.take_id();self.session.tabs.push(tab);self.session.active_tab=self.session.tabs.len()-1;
            unsafe {self.rebuild_tabs();self.navigate_current();}
        }
    }
    pub(super) unsafe fn travel(&mut self,back:bool) {
        if self.pending.is_some(){return;}
        unsafe {self.capture_active();}
        let mut tab=self.session.active_tab().clone();
        if (if back {tab.go_back()} else {tab.go_forward()}).is_some() {
            tab.view=None;unsafe {self.request_navigation(NavigationRequest::new(tab));}
        }
    }
    pub(super) unsafe fn go_up(&mut self) {
        let target=match self.current_location() {
            ShellLocation::Path(path)=>path.parent().map(|p|ShellLocation::Path(p.into())).unwrap_or(ShellLocation::ThisPc),
            ShellLocation::ThisPc=>return,
            ShellLocation::Shell {..}=>ShellLocation::ThisPc,
            ShellLocation::Search {scope,..}=>scope.clone().map(ShellLocation::Path).unwrap_or(ShellLocation::ThisPc),
        };
        unsafe {self.navigate_to(target);}
    }
    /// Refreshes breadcrumb, window title, search hint and button states.
    pub(super) unsafe fn update_address(&mut self) {
        self.publish_listary_folder();
        unsafe { self.sync_search_tab_edit(); }
        let target=self.pending.as_ref().filter(|p|p.tab.id==self.session.active_tab().id).map(|p|p.tab.current().clone()).unwrap_or_else(||self.current_location().clone());
        if self.crumbs_for.as_ref()!=Some(&target) {
            self.crumbs=if let ShellLocation::Search{query,scope}=&target{
                vec![Crumb{title:scope.as_ref().map(|p|zsdesk_core::model::explorer::path_title(p)).unwrap_or_else(||"全部本地磁盘".into()),
                    location:scope.clone().map(ShellLocation::Path).unwrap_or(ShellLocation::ThisPc)},
                    Crumb{title:format!("搜索：{query}"),location:target.clone()}]
            }else{unsafe {zsdesk_windows::shell::breadcrumb(&target)}};
            if self.crumbs.is_empty() {self.crumbs.push(zsdesk_windows::shell::Crumb{title:target.title(),location:target.clone()});}
            self.crumbs_for=Some(target.clone());
            self.layout_crumbs();
            let cue=wide(&if self.session.ui.search_all_files {"快速搜索全部本地磁盘".to_string()} else {format!("搜索 {}",target.title())});
            unsafe {SendMessageW(self.search_edit,EM_SETCUEBANNER,Some(WPARAM(1)),Some(LPARAM(cue.as_ptr() as isize)));}
        }
        // Switching tabs restores that tab's query; live typing owns the EDIT
        // text until its pending navigation catches up.
        if self.pending.is_none() && self.queued.is_none() && self.shown_tab == Some(self.session.active_tab().id)
            && unsafe { GetFocus() } != self.search_edit {
            let query = match &target { ShellLocation::Search { query, .. } => query.as_str(), _ => "" };
            if window_text(self.search_edit) != query {
                let _ = unsafe { SetWindowTextW(self.search_edit, PCWSTR(wide(query).as_ptr())) };
            }
        }
        // Do not overwrite an address while the user is editing it.
        if self.address_editing && unsafe {GetFocus()}!=self.address_edit {
            self.end_address_edit();
            let _=unsafe {SetWindowTextW(self.address_edit,PCWSTR(wide(&target.address()).as_ptr()))};
        }
        let _=unsafe {SetWindowTextW(self.hwnd,PCWSTR(wide(&format!("{} - ZSDesk",target.title())).as_ptr()))};
        self.invalidate();
    }
    pub(super) unsafe fn focus_address(&mut self) {
        self.address_editing=true;
        self.hover_crumb=None;
        let text=match self.current_location() {ShellLocation::ThisPc=>"此电脑".to_string(),l=>l.address()};
        let _=unsafe {SetWindowTextW(self.address_edit,PCWSTR(wide(&text).as_ptr()))};
        self.position_children();
        let _=unsafe {SetFocus(Some(self.address_edit))};
        unsafe {SendMessageW(self.address_edit,EM_SETSEL,Some(WPARAM(0)),Some(LPARAM(-1)));}
        self.invalidate_rect(self.layout.nav_row);
    }
    pub(super) fn end_address_edit(&mut self) {
        if !self.address_editing {return;}
        self.address_editing=false;
        let _=unsafe {ShowWindow(self.address_edit,SW_HIDE)};
        self.invalidate_rect(self.layout.nav_row);
    }
    pub(super) unsafe fn commit_address(&mut self) {
        let text=window_text(self.address_edit);
        if let Some(request)=super::terminal::parse(&text) {
            match request {
                Ok(request)=>if self.launch_terminal(&request) { self.end_address_edit(); },
                Err(message)=>self.show_message(message.into()),
            }
            return;
        }
        let lower=text.trim().to_ascii_lowercase();
        if !crate::edition::NETWORK && ["ftp://","sftp://","ssh://","smb://"].iter().any(|s|lower.starts_with(s)) {
            self.show_message(format!("ZSDesk {} 不支持 FTP/SSH 地址，请使用网络版或全量版",crate::edition::name()));
            return;
        }
        if sftp_to_unc(text.trim()).is_some() && !sshfs_installed() {
            self.show_message("SFTP/SSH 访问需要先安装 SSHFS-Win（WinFsp），安装后可直接输入 sftp:// 地址".into());
            return;
        }
        match parse_address(&text) {
            Some(location)=>{
                self.end_address_edit();
                unsafe {self.navigate_to(location);}
                if let Some(browser)=&self.browser {unsafe {browser.focus();}}
            },
            None=>{self.show_message("请输入文件夹路径".into());}
        }
    }
}
pub(super) fn parse_address(text:&str)->Option<ShellLocation> {
    let text=text.trim().trim_matches('"');
    if text.is_empty(){return None;}
    if text=="此电脑" || text.eq_ignore_ascii_case("this pc") || text.eq_ignore_ascii_case("shell:MyComputerFolder") {return Some(ShellLocation::ThisPc);}
    if text.starts_with("shell:") || text.starts_with("::{") {return Some(ShellLocation::Shell{parsing_name:text.into(),title:"Shell".into()});}
    let lower=text.to_ascii_lowercase();
    // FTP sites open in the Windows Shell FTP folder.
    if lower.starts_with("ftp://") {
        let host=text[6..].split(['/','\\']).next().unwrap_or("FTP").rsplit('@').next().unwrap_or("FTP").to_string();
        return Some(ShellLocation::Shell{parsing_name:text.into(),title:host});
    }
    if let Some(unc)=smb_to_unc(text) {return Some(ShellLocation::Path(unc));}
    if let Some(unc)=sftp_to_unc(text) {return Some(ShellLocation::Path(unc));}
    // Shell resolves availability; there is no synchronous filesystem probe on the UI thread.
    Some(ShellLocation::Path(PathBuf::from(text)))
}

/// `smb://host/share/dir` → `\\host\share\dir`.
pub(super) fn smb_to_unc(text:&str)->Option<PathBuf> {
    let rest=strip_scheme(text,&["smb://"])?;
    let rest=rest.trim_matches('/');
    (!rest.is_empty()).then(||PathBuf::from(format!(r"\\{}",rest.replace('/',"\\"))))
}

/// `sftp://user@host:port/path` (or `ssh://`) → SSHFS-Win path
/// `\\sshfs.r\user@host!port\path` (absolute path on the server).
pub(super) fn sftp_to_unc(text:&str)->Option<PathBuf> {
    let rest=strip_scheme(text,&["sftp://","ssh://"])?;
    let (authority,path)=rest.split_once('/').unwrap_or((rest,""));
    if authority.is_empty() {return None;}
    let (user_host,port)=match authority.rsplit_once(':') {
        Some((h,p)) if !p.is_empty() && p.chars().all(|c|c.is_ascii_digit()) => (h,Some(p)),
        _ => (authority,None),
    };
    let mut target=format!(r"\\sshfs.r\{user_host}");
    if let Some(port)=port.filter(|p|*p!="22") {target.push('!');target.push_str(port);}
    for part in path.split('/').filter(|p|!p.is_empty()) {target.push('\\');target.push_str(part);}
    Some(PathBuf::from(target))
}

/// Items an open request asks to select: a multi-selection wins over the single
/// name a launch argument carries.
fn revealed_names(request:crate::instance::OpenRequest)->Vec<std::ffi::OsString>{
    if request.selections.is_empty() {request.selection.into_iter().collect()}
    else {request.selections}
}
fn strip_scheme<'a>(text:&'a str,schemes:&[&str])->Option<&'a str> {
    schemes.iter().find_map(|s| (text.len()>=s.len() && text[..s.len()].eq_ignore_ascii_case(s)).then(||&text[s.len()..]))
}

/// SSHFS-Win (WinFsp) provides the `\\sshfs*` network provider used for SFTP.
pub(super) fn sshfs_installed()->bool {
    ["ProgramFiles","ProgramFiles(x86)"].iter().filter_map(|v|std::env::var_os(v))
        .any(|dir|std::path::Path::new(&dir).join(r"SSHFS-Win\bin\sshfs-win.exe").exists())
}
pub(super) fn window_text(hwnd:HWND)->String {
    let length=unsafe {GetWindowTextLengthW(hwnd)}.max(0) as usize;
    let mut buffer=vec![0;length+1];let copied=unsafe {GetWindowTextW(hwnd,&mut buffer)}.max(0) as usize;
    String::from_utf16_lossy(&buffer[..copied])
}
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn a_reveal_request_prefers_the_named_items() {
        use crate::instance::OpenRequest;
        let many=revealed_names(OpenRequest{location:ShellLocation::ThisPc,selection:Some("a.txt".into()),
            selections:vec!["b.txt".into(),"c.txt".into()]});
        assert_eq!(many,vec![std::ffi::OsString::from("b.txt"),std::ffi::OsString::from("c.txt")]);
        let one=revealed_names(OpenRequest{location:ShellLocation::ThisPc,selection:Some("a.txt".into()),selections:Vec::new()});
        assert_eq!(one,vec![std::ffi::OsString::from("a.txt")]);
        assert!(revealed_names(OpenRequest{location:ShellLocation::ThisPc,selection:None,selections:Vec::new()}).is_empty());
    }
    #[test] fn address_accepts_shell_unc_and_quoted_paths_without_io() {
        assert_eq!(parse_address("  此电脑 "),Some(ShellLocation::ThisPc));
        assert_eq!(parse_address("\"D:\\not-yet-mounted\\folder\""),Some(ShellLocation::Path(PathBuf::from("D:\\not-yet-mounted\\folder"))));
        assert!(matches!(parse_address("shell:RecycleBinFolder"),Some(ShellLocation::Shell{..})));
        assert_eq!(parse_address(" "),None);
    }
    #[test] fn remote_addresses_map_to_shell_and_unc() {
        assert!(matches!(parse_address("ftp://user@ftp.example.com/pub"),Some(ShellLocation::Shell{title,..}) if title=="ftp.example.com"));
        assert_eq!(parse_address("smb://nas/共享/文档"),Some(ShellLocation::Path(PathBuf::from(r"\\nas\共享\文档"))));
        assert_eq!(sftp_to_unc("sftp://dev@10.0.0.5/var/log"),Some(PathBuf::from(r"\\sshfs.r\dev@10.0.0.5\var\log")));
        assert_eq!(sftp_to_unc("SSH://dev@host:2222"),Some(PathBuf::from(r"\\sshfs.r\dev@host!2222")));
        assert_eq!(sftp_to_unc("sftp://host:22/"),Some(PathBuf::from(r"\\sshfs.r\host")));
        assert_eq!(sftp_to_unc("sftp://"),None);
        assert_eq!(sftp_to_unc(r"C:\sftp"),None);
    }
}
