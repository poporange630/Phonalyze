use objc2::{runtime::Sel, sel, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
use objc2_foundation::NSString;

pub fn install() {
    let mtm = MainThreadMarker::new().expect("macOS UI thread");
    let bar = NSMenu::new(mtm);
    let add = |title: &str, actions: &[(&str, Sel, &str)]| {
        let entry = NSMenuItem::new(mtm);
        let menu = NSMenu::new(mtm);
        menu.setTitle(&NSString::from_str(title));
        for &(label, action, key) in actions {
            // SAFETY: All selectors below are standard single-sender AppKit actions.
            unsafe {
                menu.addItemWithTitle_action_keyEquivalent(
                    &NSString::from_str(label),
                    Some(action),
                    &NSString::from_str(key),
                );
            }
        }
        bar.addItem(&entry);
        entry.setSubmenu(Some(&menu));
    };
    add(
        "Phonalyze",
        &[
            ("关于 Phonalyze", sel!(orderFrontStandardAboutPanel:), ""),
            ("隐藏 Phonalyze", sel!(hide:), "h"),
            ("退出 Phonalyze", sel!(terminate:), "q"),
        ],
    );
    add(
        "编辑",
        &[
            ("撤销", sel!(undo:), "z"),
            ("重做", sel!(redo:), "Z"),
            ("剪切", sel!(cut:), "x"),
            ("复制", sel!(copy:), "c"),
            ("粘贴", sel!(paste:), "v"),
            ("全选", sel!(selectAll:), "a"),
        ],
    );
    add(
        "窗口",
        &[
            ("最小化", sel!(performMiniaturize:), "m"),
            ("关闭窗口", sel!(performClose:), "w"),
        ],
    );
    NSApplication::sharedApplication(mtm).setMainMenu(Some(&bar));
}
