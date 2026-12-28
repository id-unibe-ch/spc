// Loaded first as a classic script: hardens the main window against prototype pollution.
// Tauri's `freezePrototype` option would also freeze it in the portal login window and
// break the portal's scripts, so the main window does it here instead.
Object.freeze(Object.prototype);
