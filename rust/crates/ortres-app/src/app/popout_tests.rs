use std::future::Future as _;
use std::task::{Context as TaskContext, Poll};

use gpui_kit::{AppContext as _, Task, TestAppContext};

use super::{FILE, Popped, keep_in, open, open_routes, read_routes, restore, write_routes};
use crate::screens::thread::page::Layout;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

#[gpui_kit::test]
fn a_popped_thread_opens_in_its_own_window_and_returns_after_restart(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let folder = std::env::temp_dir().join(format!("ortres-popout-{}", std::process::id()));
    let path = folder.join(FILE);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    cx.update(|cx| keep_in(path.clone(), cx));
    cx.update(crate::app::window::keep);

    let opening = cx.update(crate::open_app_window);
    cx.run_until_parked();
    let (main, shell) = ready(opening).expect("the main window opens");
    cx.update(|cx| open("/env-1/thread-1".into(), cx));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
    assert_eq!(read_routes(&path), vec!["/env-1/thread-1"]);
    assert!(cx.update(|cx| Layout::panel_open("thread-1", cx)));

    let popped = cx
        .update(|cx| {
            cx.windows()
                .into_iter()
                .find(|window| window.window_id() != main.window_id())
        })
        .expect("the thread window is open");
    cx.update_window(popped, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    assert!(read_routes(&path).is_empty());
    cx.update(|cx| crate::shell::navigate("/settings/general", cx));
    cx.run_until_parked();
    let shown = cx.read(|cx| shell.read(cx).route().pathname().to_owned());
    assert_eq!(shown, "/settings/general");

    write_routes(&path, &["/env-2/thread-2".into()]);
    cx.update(|cx| {
        let state = cx.default_global::<Popped>();
        state.restored = false;
        state.routes.clear();
        state.windows.clear();
        restore(cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
    assert_eq!(cx.update(|cx| open_routes(cx)), vec!["/env-2/thread-2"]);
    let _ = std::fs::remove_dir_all(&folder);
}
