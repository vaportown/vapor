# Reviewed Sessions views

A person can give one local view access to the session records they review. The person chooses the display aliases and confirms each row. A live row shows the current lifecycle state and moves when the session has newer activity. A saved row keeps the reviewed state and its place in the original activity order. A source withdrawal or project move removes either kind of row. A new review gets a new row reference.

The host can verify the original creation of newly dispatched ordinary and Mission sessions. An existing record without that evidence can be reviewed as a saved row. A saved row can describe what the person saw in the permitted host store, including an older entry. It never starts following changes on that person's behalf. The reader receives a state, aliases, and opaque row and revision IDs. A session's title, prompt, project path, and underlying record ID stay with the host.

Each local profile belongs to one host, one grant and one installation of the Sessions view. Its credential goes in the authorization header for the subscription socket or timed read. The host checks the same grant on both. The typed request and response are in `crates/vapor-proto/src/session_views.rs`. A page contains up to 50 of at most 256 reviewed sources. A stale paging cursor resets to the first page. An exact row lookup moves to its current page only while that row and revision remain available. A client clears old rows on withdrawal or disconnect before showing a new result.

## Restoring the host

The host keeps an independent authority stamp beside its store in `vapor.db.session-views`. Normal restarts preserve reviewed views. If only the database or the stamp is restored, a mismatch retires old grants and source receipts before new profiles can be issued. Restoring both files from the same earlier backup can replay a previous grant. During a full host restore, keep the daemon stopped and omit the old stamp so that the restored host requires a new review before it serves these views.
