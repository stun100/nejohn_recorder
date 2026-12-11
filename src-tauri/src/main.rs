// Release builds on Windows are GUI programs: without this, Windows also opens
// a console window, and closing it quits the app. Debug builds keep the
// console for logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    recorder_lib::run()
}
