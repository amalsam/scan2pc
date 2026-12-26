#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Arc;

use scan2pc::{hub::Hub, link, net, settings::Settings, ui};

fn main() -> eframe::Result {
    tracing_subscriber::fmt().init();

    let hub = Arc::new(Hub::new(net::pc_name(), Settings::load().folder));
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => return Err(eframe::Error::AppCreation(error.into())),
    };
    let port = runtime.block_on(link::bind()).and_then(|listener| {
        let port = listener.local_addr()?.port();
        runtime.spawn(link::serve(listener, Arc::clone(&hub)));
        Ok(port)
    });

    let result = ui::run(Arc::clone(&hub), port);
    // Dropping the connections and then the hub deletes unfinished files.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    drop(hub);
    result
}
