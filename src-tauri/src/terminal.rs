//! Native VTE sessions in the GTK container of each Explorer window.
use gtk::glib::translate::{from_glib_none, ToGlibPtr};
use gtk::{ffi, gdk, gio, glib, prelude::*};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::{CStr, CString},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
};
use tauri::{Emitter, WebviewWindow};

thread_local! {
    static PANELS: RefCell<HashMap<String, Rc<Panel>>> = RefCell::new(HashMap::new());
}

struct Session {
    id: u64,
    directory: PathBuf,
    pid: Rc<Cell<Option<libc::pid_t>>>,
    terminal: gtk::Widget,
    page: gtk::ScrolledWindow,
    cancel: gio::Cancellable,
}

impl Session {
    fn current_directory(&self) -> PathBuf {
        self.pid
            .get()
            .and_then(|pid| std::fs::read_link(format!("/proc/{pid}/cwd")).ok())
            .unwrap_or_else(|| self.directory.clone())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Panel {
    window: WebviewWindow,
    root: gtk::Box,
    tabs: gtk::Notebook,
    sessions: RefCell<Vec<Session>>,
    next_id: Cell<u64>,
}

impl Panel {
    fn new(window: &WebviewWindow) -> tauri::Result<Rc<Self>> {
        let container = window.default_vbox()?;
        let gtk_window = window.gtk_window()?;
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_no_show_all(true);
        root.set_size_request(-1, 200);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.set_border_width(4);
        let title = gtk::Label::new(Some("Terminal"));
        title.set_xalign(0.0);
        let close = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
        close.set_relief(gtk::ReliefStyle::None);
        close.set_tooltip_text(Some("Ocultar terminal (F4)"));
        header.pack_start(&title, true, true, 6);
        header.pack_end(&close, false, false, 0);

        let tabs = gtk::Notebook::new();
        tabs.set_scrollable(true);
        root.pack_start(
            &gtk::Separator::new(gtk::Orientation::Horizontal),
            false,
            false,
            0,
        );
        root.pack_start(&header, false, false, 0);
        root.pack_start(&tabs, true, true, 0);
        for child in root.children() {
            child.show_all();
        }
        container.pack_end(&root, false, false, 0);

        let panel = Rc::new(Self {
            window: window.clone(),
            root,
            tabs,
            sessions: RefCell::default(),
            next_id: Cell::new(0),
        });
        let weak = Rc::downgrade(&panel);
        close.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.hide();
            }
        });

        let label = window.label().to_owned();
        gtk_window.connect_destroy(move |_| {
            PANELS.with(|panels| panels.borrow_mut().remove(&label));
        });
        Ok(panel)
    }

    fn notify(&self, error: Option<&str>) {
        let _ = self.window.emit_to(
            self.window.label(),
            "fx:terminal-state",
            json!({"visible":self.root.is_visible(),"error":error}),
        );
    }

    fn hide(&self) {
        self.root.hide();
        let _ = self.window.with_webview(|view| view.inner().grab_focus());
        self.notify(None);
    }

    fn remove(&self, id: u64) {
        let mut sessions = self.sessions.borrow_mut();
        let Some(index) = sessions.iter().position(|session| session.id == id) else {
            return;
        };
        let session = sessions.remove(index);
        let empty = sessions.is_empty();
        drop(sessions);
        if let Some(page) = self.tabs.page_num(&session.page) {
            self.tabs.remove_page(Some(page));
        }
        if empty {
            self.hide();
        }
    }

    fn select(&self, session: &Session) {
        if let Some(page) = self.tabs.page_num(&session.page) {
            self.tabs.set_current_page(Some(page));
        }
        self.root.show();
        session.terminal.grab_focus();
        self.notify(None);
    }

    fn open(self: &Rc<Self>, directory: &Path) -> Result<(), String> {
        if let Some(session) = self
            .sessions
            .borrow()
            .iter()
            .find(|session| session.current_directory() == directory)
        {
            self.select(session);
            return Ok(());
        }

        let working_directory = CString::new(directory.as_os_str().as_bytes())
            .map_err(|_| "La ruta de la terminal contiene un carácter inválido.")?;
        let shell = std::env::var_os("SHELL")
            .filter(|shell| Path::new(shell).is_absolute())
            .and_then(|shell| CString::new(shell.as_bytes()).ok())
            .unwrap_or_else(|| c"/bin/sh".to_owned());

        let terminal = vte::create();
        let page = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        page.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        page.set_min_content_height(120);
        page.set_propagate_natural_height(false);
        page.add(&terminal);

        let tab = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let name = directory
            .file_name()
            .unwrap_or(directory.as_os_str())
            .to_string_lossy();
        let title = gtk::Label::new(Some(&name));
        title.set_tooltip_text(Some(&directory.to_string_lossy()));
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.set_max_width_chars(23);
        let close = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
        close.set_relief(gtk::ReliefStyle::None);
        close.set_tooltip_text(Some("Cerrar sesión de terminal"));
        tab.pack_start(&title, true, true, 0);
        tab.pack_end(&close, false, false, 0);
        tab.show_all();
        self.tabs.append_page(&page, Some(&tab));
        page.show_all();

        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let weak = Rc::downgrade(self);
        close.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.remove(id);
            }
        });
        let weak = Rc::downgrade(self);
        terminal.connect_local("child-exited", false, move |_| {
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(panel) = weak.upgrade() {
                    panel.remove(id);
                }
            });
            None
        });

        let weak = Rc::downgrade(self);
        terminal.connect_key_press_event(move |widget, event| {
            use gdk::{keys::constants as keys, ModifierType as Mods};
            let modifiers = event.state()
                & (Mods::CONTROL_MASK | Mods::SHIFT_MASK | Mods::MOD1_MASK | Mods::SUPER_MASK);
            if event.keyval() == keys::F4 && (modifiers.is_empty() || modifiers == Mods::SHIFT_MASK)
            {
                if let Some(panel) = weak.upgrade() {
                    panel.hide();
                }
                return glib::Propagation::Stop;
            }
            if modifiers == (Mods::CONTROL_MASK | Mods::SHIFT_MASK) {
                match event.keyval() {
                    keys::c | keys::C => vte::copy(widget),
                    keys::v | keys::V => vte::paste(widget),
                    _ => return glib::Propagation::Proceed,
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

        let pid = Rc::new(Cell::new(None));
        let cancel = gio::Cancellable::new();
        let session = Session {
            id,
            directory: directory.to_owned(),
            pid: pid.clone(),
            terminal: terminal.clone(),
            page,
            cancel: cancel.clone(),
        };
        self.select(&session);
        self.sessions.borrow_mut().push(session);

        let weak = Rc::downgrade(self);
        let spawn_cancellable = cancel.clone();
        vte::spawn(
            &terminal,
            &working_directory,
            &shell,
            &cancel,
            move |result| match result {
                Ok(child) => pid.set(Some(child)),
                Err(error) if !spawn_cancellable.is_cancelled() => {
                    if let Some(panel) = weak.upgrade() {
                        panel.remove(id);
                        panel.notify(Some(&error));
                    }
                }
                Err(_) => (),
            },
        );
        Ok(())
    }
}

pub(crate) async fn open(
    window: &WebviewWindow,
    path: String,
    toggle: bool,
) -> Result<Value, String> {
    if window.label() != "main" && !window.label().starts_with(crate::windows::SECONDARY_PREFIX) {
        return Err("La terminal se abre en las ventanas del explorador.".into());
    }
    let (send, receive) = tauri::async_runtime::channel(1);
    let host = window.clone();
    window
        .run_on_main_thread(move || {
            let result = (|| {
                let existing = PANELS.with(|panels| panels.borrow().get(host.label()).cloned());
                if let Some(panel) = existing
                    .as_ref()
                    .filter(|panel| toggle && panel.root.is_visible())
                {
                    panel.hide();
                    return Ok(json!({"ok":1}));
                }
                let path = Path::new(&path);
                if !path.is_absolute() {
                    return Err("Abre una carpeta para iniciar la terminal.".to_owned());
                }
                let panel = if let Some(panel) = existing {
                    panel
                } else {
                    let panel = Panel::new(&host).map_err(|e| e.to_string())?;
                    PANELS.with(|panels| {
                        panels
                            .borrow_mut()
                            .insert(host.label().to_owned(), panel.clone())
                    });
                    panel
                };
                panel.open(path)?;
                Ok(json!({"ok":1}))
            })();
            let _ = send.try_send(result);
        })
        .map_err(|e| e.to_string())?;
    let mut receive = receive;
    receive
        .recv()
        .await
        .ok_or_else(|| "No se pudo abrir la terminal.".to_owned())?
}

mod vte {
    use super::*;
    use libc::{c_char, c_int, c_long, c_uint, c_void};

    type Terminal = ffi::GtkWidget;
    type Done = Box<dyn FnOnce(Result<libc::pid_t, String>)>;

    #[link(name = "vte-2.91")]
    extern "C" {
        fn vte_terminal_new() -> *mut Terminal;
        fn vte_terminal_set_size(terminal: *mut Terminal, cols: c_long, rows: c_long);
        fn vte_terminal_set_scrollback_lines(terminal: *mut Terminal, lines: c_long);
        fn vte_terminal_set_color_background(
            terminal: *mut Terminal,
            color: *const gdk::ffi::GdkRGBA,
        );
        fn vte_terminal_set_color_foreground(
            terminal: *mut Terminal,
            color: *const gdk::ffi::GdkRGBA,
        );
        fn vte_terminal_copy_clipboard_format(terminal: *mut Terminal, format: c_uint);
        fn vte_terminal_paste_clipboard(terminal: *mut Terminal);
        fn vte_terminal_spawn_async(
            terminal: *mut Terminal,
            pty_flags: c_uint,
            working_directory: *const c_char,
            argv: *mut *mut c_char,
            envv: *mut *mut c_char,
            spawn_flags: glib::ffi::GSpawnFlags,
            child_setup: glib::ffi::GSpawnChildSetupFunc,
            child_setup_data: *mut c_void,
            child_setup_destroy: glib::ffi::GDestroyNotify,
            timeout: c_int,
            cancellable: *mut gio::ffi::GCancellable,
            callback: extern "C" fn(
                *mut Terminal,
                libc::pid_t,
                *mut glib::ffi::GError,
                *mut c_void,
            ),
            user_data: *mut c_void,
        );
    }

    // All widgets passed to these wrappers originate from the VTE constructor.
    pub(super) fn create() -> gtk::Widget {
        unsafe {
            let terminal = vte_terminal_new();
            vte_terminal_set_size(terminal, 80, 8);
            vte_terminal_set_scrollback_lines(terminal, 4000);
            vte_terminal_set_color_background(
                terminal,
                gdk::RGBA::new(0.08, 0.09, 0.10, 1.0).to_glib_none().0,
            );
            vte_terminal_set_color_foreground(
                terminal,
                gdk::RGBA::new(0.93, 0.93, 0.92, 1.0).to_glib_none().0,
            );
            from_glib_none(terminal)
        }
    }

    pub(super) fn copy(widget: &gtk::Widget) {
        unsafe { vte_terminal_copy_clipboard_format(widget.to_glib_none().0, 1) };
        // VTE_FORMAT_TEXT
    }

    pub(super) fn paste(widget: &gtk::Widget) {
        unsafe { vte_terminal_paste_clipboard(widget.to_glib_none().0) };
    }

    pub(super) fn spawn(
        widget: &gtk::Widget,
        directory: &CStr,
        shell: &CStr,
        cancel: &gio::Cancellable,
        done: impl FnOnce(Result<libc::pid_t, String>) + 'static,
    ) {
        extern "C" fn complete(
            _: *mut Terminal,
            pid: libc::pid_t,
            error: *mut glib::ffi::GError,
            data: *mut c_void,
        ) {
            // VTE invokes this callback exactly once, including on cancellation.
            let done = unsafe { *Box::from_raw(data.cast::<Done>()) };
            if error.is_null() {
                done(Ok(pid));
            } else {
                let message = unsafe { CStr::from_ptr((*error).message) }.to_string_lossy();
                done(Err(format!("No se pudo iniciar la terminal: {message}")));
            }
        }

        let mut argv = [shell.as_ptr().cast_mut(), std::ptr::null_mut()];
        let data = Box::into_raw(Box::new(Box::new(done) as Done));
        // The async API copies argv and the working directory before returning.
        unsafe {
            vte_terminal_spawn_async(
                widget.to_glib_none().0,
                0,
                directory.as_ptr(),
                argv.as_mut_ptr(),
                std::ptr::null_mut(),
                0,
                None,
                std::ptr::null_mut(),
                None,
                15000,
                cancel.to_glib_none().0,
                complete,
                data.cast(),
            );
        }
    }
}
