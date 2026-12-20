//! Screen reader support for Destrier windows.
//!
//! The runtime loads this library while a window opens, the way it loads SDL,
//! and talks to it through four C functions. The `ui` module describes what
//! the window shows as plain text (one line per node), this library turns it
//! into an AccessKit tree and hands it to the system's accessibility service
//! (AT-SPI on Linux, NSAccessibility on macOS). What a screen reader asks for
//! (press a button, focus a field, type a value) comes back as short lines the
//! runtime reads with `destrier_access_take`.
//!
//! The tree text:
//!
//! ```text
//! focus <id>
//! language <code>
//! <id>\t<parent>\t<role>\t<x> <y> <width> <height>\t<level>\t<states>\t<label>\t<value>\t<tooltip>
//! ```
//!
//! The `language` line (the window's, such as `en` or `fr`) may be left
//! out. The first node is the root (its parent is `-`); a parent comes before its
//! children, and children keep their order. States are letters: `f` can take
//! focus, `c` can be pressed, `t`/`o` toggled on/off, `d` disabled, `e`/`x`
//! expanded/collapsed, `s` selected, `+` can go up and down (sliders).

use accesskit::{
    Action, ActionData, ActionRequest, Node, NodeId, Rect, Role, Toggled, TreeId, TreeInfo,
    TreeUpdate,
};
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void};
use std::sync::{Arc, Mutex};

/// Reads the tree text into a full AccessKit update, or says which line is wrong.
pub fn parse_tree(text: &str) -> Result<TreeUpdate, String> {
    let mut focus = None;
    let mut language: Option<String> = None;
    let mut root = None;
    let mut order: Vec<(u64, Node)> = Vec::new();
    let mut children: Vec<(u64, u64)> = Vec::new();
    for (number, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("language ") {
            language = Some(rest.trim().to_string());
            continue;
        }
        if let Some(rest) = line.strip_prefix("focus ") {
            focus = Some(
                rest.trim()
                    .parse::<u64>()
                    .map_err(|_| wrong(number, line))?,
            );
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 9 {
            return Err(wrong(number, line));
        }
        let id: u64 = fields[0].parse().map_err(|_| wrong(number, line))?;
        let mut node = Node::new(role(fields[2]));
        let bounds: Vec<f64> = fields[3]
            .split(' ')
            .map(|part| part.parse::<f64>())
            .collect::<Result<_, _>>()
            .map_err(|_| wrong(number, line))?;
        if bounds.len() == 4 {
            node.set_bounds(Rect {
                x0: bounds[0],
                y0: bounds[1],
                x1: bounds[0] + bounds[2],
                y1: bounds[1] + bounds[3],
            });
        }
        if let Ok(level) = fields[4].parse::<usize>()
            && level > 0
        {
            node.set_level(level);
        }
        for state in fields[5].chars() {
            match state {
                'f' => {
                    node.add_action(Action::Focus);
                }
                'c' => node.add_action(Action::Click),
                't' => node.set_toggled(Toggled::True),
                'o' => node.set_toggled(Toggled::False),
                'd' => node.set_disabled(),
                'e' => {
                    node.set_expanded(true);
                    node.add_action(Action::Collapse);
                }
                'x' => {
                    node.set_expanded(false);
                    node.add_action(Action::Expand);
                }
                's' => node.set_selected(true),
                '+' => {
                    node.add_action(Action::Increment);
                    node.add_action(Action::Decrement);
                }
                _ => {}
            }
        }
        if !fields[6].is_empty() {
            node.set_label(fields[6]);
        }
        if !fields[7].is_empty() {
            match (node.role(), fields[7].parse::<f64>()) {
                (Role::Slider | Role::ProgressIndicator, Ok(number)) => {
                    node.set_numeric_value(number);
                    node.set_min_numeric_value(0.0);
                    node.set_max_numeric_value(1.0);
                }
                _ => {
                    node.set_value(fields[7]);
                    if matches!(node.role(), Role::TextInput | Role::MultilineTextInput) {
                        node.add_action(Action::SetValue);
                    }
                }
            }
        }
        if !fields[8].is_empty() {
            node.set_tooltip(fields[8]);
        }
        if fields[1] == "-" {
            if root.is_some() {
                return Err(wrong(number, line));
            }
            root = Some(id);
        } else {
            let parent: u64 = fields[1].parse().map_err(|_| wrong(number, line))?;
            if !order.iter().any(|(known, _)| *known == parent) {
                return Err(wrong(number, line));
            }
            children.push((parent, id));
        }
        order.push((id, node));
    }
    let root = root.ok_or("the tree has no root node")?;
    let mut nodes = Vec::with_capacity(order.len());
    for (id, mut node) in order {
        let own: Vec<NodeId> = children
            .iter()
            .filter(|(parent, _)| *parent == id)
            .map(|(_, child)| NodeId(*child))
            .collect();
        if !own.is_empty() {
            node.set_children(own);
        }
        if id == root
            && let Some(language) = &language
        {
            node.set_language(language.as_str());
        }
        nodes.push((NodeId(id), node));
    }
    let mut info = TreeInfo::new(NodeId(root));
    info.toolkit_name = Some("Destrier".to_string());
    info.toolkit_version = Some(env!("CARGO_PKG_VERSION").to_string());
    let focus = match focus {
        Some(id) if nodes.iter().any(|(known, _)| known.0 == id) => NodeId(id),
        _ => NodeId(root),
    };
    Ok(TreeUpdate {
        nodes,
        tree: Some(info),
        tree_id: TreeId::ROOT,
        focus,
    })
}

fn wrong(number: usize, line: &str) -> String {
    format!("line {} of the tree is not a node: {line}", number + 1)
}

fn role(word: &str) -> Role {
    match word {
        "window" => Role::Window,
        "button" => Role::Button,
        "link" => Role::Link,
        "label" => Role::Label,
        "paragraph" => Role::Paragraph,
        "heading" => Role::Heading,
        "text_input" => Role::TextInput,
        "text_area" => Role::MultilineTextInput,
        "check_box" => Role::CheckBox,
        "switch" => Role::Switch,
        "radio" => Role::RadioButton,
        "slider" => Role::Slider,
        "progress" => Role::ProgressIndicator,
        "combo_box" => Role::ComboBox,
        "list" => Role::List,
        "list_item" => Role::ListItem,
        "menu" => Role::Menu,
        "menu_item" => Role::MenuItem,
        "dialog" => Role::Dialog,
        "image" => Role::Image,
        "video" => Role::Video,
        "audio" => Role::Audio,
        "table" => Role::Table,
        "row" => Role::Row,
        "cell" => Role::Cell,
        "tab_list" => Role::TabList,
        "tab" => Role::Tab,
        "navigation" => Role::Navigation,
        "header" => Role::Banner,
        "footer" => Role::ContentInfo,
        "main" => Role::Main,
        "section" => Role::Section,
        "article" => Role::Article,
        "radio_group" => Role::RadioGroup,
        "option" => Role::ListBoxOption,
        "status" => Role::Status,
        _ => Role::GenericContainer,
    }
}

/// What a screen reader asked for, as the line the runtime hands to `ui`:
/// `<id> press`, `<id> focus`, `<id> up`, `<id> down` or `<id> set <text>`.
pub fn told(request: &ActionRequest) -> Option<String> {
    let id = request.target_node.0;
    let word = match request.action {
        Action::Click | Action::Expand | Action::Collapse => "press".to_string(),
        Action::Focus => "focus".to_string(),
        Action::Increment => "up".to_string(),
        Action::Decrement => "down".to_string(),
        Action::SetValue | Action::ReplaceSelectedText => match &request.data {
            Some(ActionData::Value(text)) => format!("set {}", text.replace('\n', " ")),
            _ => return None,
        },
        _ => return None,
    };
    Some(format!("{id} {word}"))
}

struct Shared {
    tree: Mutex<Option<TreeUpdate>>,
    asked: Mutex<VecDeque<String>>,
}

fn shared() -> &'static Arc<Shared> {
    static SHARED: std::sync::OnceLock<Arc<Shared>> = std::sync::OnceLock::new();
    SHARED.get_or_init(|| {
        Arc::new(Shared {
            tree: Mutex::new(None),
            asked: Mutex::new(VecDeque::new()),
        })
    })
}

struct Activation(Arc<Shared>);

impl accesskit::ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        // A screen reader starts listening: the window tells its tree from
        // now on (the first one, when none was told yet, makes the adapter
        // active).
        if let Ok(mut asked) = self.0.asked.lock() {
            asked.push_back("0 on".to_string());
        }
        self.0.tree.lock().ok()?.clone()
    }
}

struct Actions(Arc<Shared>);

impl accesskit::ActionHandler for Actions {
    fn do_action(&mut self, request: ActionRequest) {
        if let (Some(line), Ok(mut asked)) = (told(&request), self.0.asked.lock()) {
            asked.push_back(line);
        }
    }
}

#[cfg(target_os = "linux")]
struct Deactivation;

#[cfg(target_os = "linux")]
impl accesskit::DeactivationHandler for Deactivation {
    fn deactivate_accessibility(&mut self) {}
}

#[cfg(target_os = "linux")]
type Adapter = accesskit_unix::Adapter;

#[cfg(target_os = "macos")]
type Adapter = accesskit_macos::SubclassingAdapter;

#[cfg(windows)]
type Adapter = accesskit_windows::SubclassingAdapter;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
type Adapter = ();

thread_local! {
    static ADAPTER: std::cell::RefCell<Option<Adapter>> = const { std::cell::RefCell::new(None) };
}

/// Starts telling the system about the window. `window` is the `NSWindow`
/// on macOS, the `HWND` on Windows, and unused on Linux. Returns 1 when an
/// adapter runs.
///
/// # Safety
///
/// On macOS `window` must be a valid `NSWindow` pointer with a content view;
/// on Windows a valid window not shown yet. Every call must come from the
/// thread that made the window.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn destrier_access_start(window: *mut c_void) -> c_int {
    let shared = shared();
    #[cfg(target_os = "linux")]
    let adapter: Option<Adapter> = {
        let _ = window;
        Some(accesskit_unix::Adapter::new(
            Activation(Arc::clone(shared)),
            Actions(Arc::clone(shared)),
            Deactivation,
        ))
    };
    #[cfg(target_os = "macos")]
    let adapter: Option<Adapter> = if window.is_null() {
        None
    } else {
        Some(unsafe {
            accesskit_macos::SubclassingAdapter::for_window(
                window,
                Activation(Arc::clone(shared)),
                Actions(Arc::clone(shared)),
            )
        })
    };
    #[cfg(windows)]
    let adapter: Option<Adapter> = if window.is_null() {
        None
    } else {
        Some(accesskit_windows::SubclassingAdapter::new(
            accesskit_windows::HWND(window),
            Activation(Arc::clone(shared)),
            Actions(Arc::clone(shared)),
        ))
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let adapter: Option<Adapter> = {
        let _ = (window, shared);
        None
    };
    let started = adapter.is_some();
    ADAPTER.with(|cell| *cell.borrow_mut() = adapter);
    started as c_int
}

/// Replaces the tree with the one in `text` (see the crate documentation).
/// Returns 1 when the text was read, 0 when it was not a tree.
///
/// # Safety
///
/// `text` must point to `length` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn destrier_access_update(text: *const c_char, length: usize) -> c_int {
    if text.is_null() {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(text as *const u8, length) };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return 0;
    };
    let Ok(update) = parse_tree(text) else {
        return 0;
    };
    if let Ok(mut tree) = shared().tree.lock() {
        *tree = Some(update.clone());
    }
    ADAPTER.with(|cell| {
        if let Some(adapter) = cell.borrow_mut().as_mut() {
            #[cfg(target_os = "linux")]
            adapter.update_if_active(|| update);
            #[cfg(any(target_os = "macos", windows))]
            if let Some(events) = adapter.update_if_active(|| update) {
                events.raise();
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
            let _ = (adapter, update);
        }
    });
    1
}

/// Tells the system whether the window has the keyboard.
#[unsafe(no_mangle)]
pub extern "C" fn destrier_access_focus(focused: c_int) {
    ADAPTER.with(|cell| {
        if let Some(adapter) = cell.borrow_mut().as_mut() {
            #[cfg(target_os = "linux")]
            adapter.update_window_focus_state(focused != 0);
            #[cfg(target_os = "macos")]
            if let Some(events) = adapter.update_view_focus_state(focused != 0) {
                events.raise();
            }
            // On Windows the adapter follows the window's own messages.
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let _ = (adapter, focused);
        }
    });
}

/// Copies the oldest thing a screen reader asked for into `buffer` and
/// returns its length, or returns 0 when nothing waits. A line longer than
/// `size` is cut.
///
/// # Safety
///
/// `buffer` must point to `size` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn destrier_access_take(buffer: *mut c_char, size: usize) -> usize {
    let Some(line) = shared()
        .asked
        .lock()
        .ok()
        .and_then(|mut asked| asked.pop_front())
    else {
        return 0;
    };
    let mut length = line.len().min(size);
    while !line.is_char_boundary(length) {
        length -= 1;
    }
    unsafe { std::ptr::copy_nonoverlapping(line.as_ptr(), buffer as *mut u8, length) };
    length
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = "focus 3\nlanguage fr\n\
        1\t-\twindow\t0 0 400 300\t0\t\tNotes\t\t\n\
        2\t1\theading\t10 10 200 30\t1\t\tToday\t\t\n\
        3\t1\ttext_input\t10 50 200 30\t0\tf\tTitle\tMilk\tWhat to buy\n\
        4\t1\tcheck_box\t10 90 20 20\t0\tfct\tDone\t\t\n";

    #[test]
    fn a_tree_becomes_nodes_with_their_children() {
        let update = parse_tree(TREE).unwrap();
        assert_eq!(update.focus, NodeId(3));
        assert_eq!(update.tree.unwrap().root, NodeId(1));
        let (_, window) = &update.nodes[0];
        assert_eq!(window.role(), Role::Window);
        assert_eq!(window.language(), Some("fr"));
        assert_eq!(window.children(), &[NodeId(2), NodeId(3), NodeId(4)]);
        let (_, heading) = &update.nodes[1];
        assert_eq!(heading.level(), Some(1));
        let (_, field) = &update.nodes[2];
        assert_eq!(field.label(), Some("Title"));
        assert_eq!(field.value(), Some("Milk"));
        assert_eq!(field.tooltip(), Some("What to buy"));
        assert!(field.supports_action(Action::SetValue));
        let (_, check) = &update.nodes[3];
        assert_eq!(check.toggled(), Some(Toggled::True));
        assert!(check.supports_action(Action::Click));
        assert_eq!(
            check.bounds(),
            Some(Rect {
                x0: 10.0,
                y0: 90.0,
                x1: 30.0,
                y1: 110.0
            })
        );
    }

    #[test]
    fn a_child_before_its_parent_is_refused() {
        let text = "2\t1\tbutton\t0 0 1 1\t0\tc\tGo\t\t\n1\t-\twindow\t0 0 1 1\t0\t\tW\t\t\n";
        assert!(parse_tree(text).unwrap_err().contains("line 1"));
    }

    #[test]
    fn requests_come_back_as_short_lines() {
        let asked = |action, data| ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: NodeId(7),
            data,
        };
        assert_eq!(told(&asked(Action::Click, None)).unwrap(), "7 press");
        assert_eq!(told(&asked(Action::Focus, None)).unwrap(), "7 focus");
        assert_eq!(told(&asked(Action::Increment, None)).unwrap(), "7 up");
        let typed = Some(ActionData::Value("eggs".into()));
        assert_eq!(told(&asked(Action::SetValue, typed)).unwrap(), "7 set eggs");
        assert_eq!(told(&asked(Action::ScrollDown, None)), None);
    }

    #[test]
    fn the_library_hands_requests_over_in_order() {
        shared()
            .asked
            .lock()
            .unwrap()
            .extend(["1 press".to_string(), "2 focus".to_string()]);
        let mut buffer = [0 as c_char; 16];
        let length = unsafe { destrier_access_take(buffer.as_mut_ptr(), buffer.len()) };
        let first: Vec<u8> = buffer[..length].iter().map(|byte| *byte as u8).collect();
        assert_eq!(first, b"1 press");
        let length = unsafe { destrier_access_take(buffer.as_mut_ptr(), buffer.len()) };
        assert_eq!(length, 7);
        assert_eq!(unsafe { destrier_access_take(buffer.as_mut_ptr(), 16) }, 0);
    }
}
