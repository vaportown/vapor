# A reviewed Fuel window

A person can share the measured Fuel of selected local Mission passes in fixed UTC time bins. Start with a reviewed Sessions profile. The host needs the Mission launch and the original session creation in the same local transaction. Historical or imported sessions without that evidence stay outside the chart.

1. Run `vapor sessions view read desk.json` to obtain the current row and revision for each pass.
2. Give those pairs to `vapor fuel view prepare desk.json --stdin` in a JSON object with `rows` and `window`. The window contains `start_secs`, `bucket_secs` and `buckets`. For example, 24 bins of 3600 seconds cover one day from the chosen starting second. Intervals include their start and exclude their end.
3. Review the proposed bins, including the count of unpriced passes. Pass the returned `grant_id` and `receipt` as JSON to `vapor fuel view admit desk.json chart.json --stdin`. The new profile is a private file. A source or price change during review may require a fresh proposal.
4. Run `vapor fuel view read chart.json` to read the live series. Use `vapor fuel view revoke chart.json` on the issuing host to withdraw the whole view. Removing one of the selected Sessions rows also removes that source from the chart.

Each bin carries a grant-scoped mark ID, source revision, start time, measured microfuel as an exact decimal string, and counts of measured and unpriced passes. One million microfuel equals one Fuel. A measured zero counts as measured. A bin with unpriced passes gives a measured subtotal. New Sessions admissions require their own review before they can enter an existing financial projection.

The host accepts only the typed `fuel.window` read on its restricted local query transport. The grant fixes the interval and the original member set. Display clients receive up to 64 bins computed from up to 256 reviewed members. They receive no prompts, source labels, underlying Mission identifiers, individual receipts or spend authority. User-authored presentation documents carry no credentials. A host adapter supplies the display projection. Saving a point or disclosing it to a named recipient requires a separate decision, with fresh source resolution against the owning host.

A client can use the Swift SDK or transfer the local CLI result to a trusted renderer in memory. Scrubbing and text rendering are local operations. A disconnected live view drops its displayed values. Any separately permitted saved copy must identify itself as saved.
