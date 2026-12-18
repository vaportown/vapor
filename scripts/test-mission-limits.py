# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Use only the synthetic local wrappers from test-mission-keep.py."""


class Limit:
    def __init__(self, host, mission, cli, kept, read, starts, eventually):
        self.host = host
        self.mission = mission
        self.cli = cli
        self.kept = kept
        self.read = read
        self.starts = starts
        self.eventually = eventually

    def send(self, action, rejected=False, **fields):
        body = {"action": action, "host_id": self.host, **fields}
        return self.cli("limits", self.mission, "--json-stdin", body=body, rejected=rejected)

    def quote(self, cap, rejected=False):
        return self.send("preview", expected_revision=self.kept()["revision"],
                         starts_per_hour=cap, rejected=rejected)

    def preview(self):
        self.old = self.quote(2)
        assert self.old["status"] == "proposed"
        assert self.old == self.quote(2)
        assert self.old["review"]["project"] == "sample"
        assert self.old["review"]["starts_per_hour"] == 2
        assert self.old["helper_microfuel"] == 0
        assert not self.read("SELECT 1 FROM definition_heads WHERE owner LIKE 'mission/%'")

    def confirm(self):
        self.send("accept", rejected=True, proposal_id=self.old["proposal_id"])
        first = self.quote(1)
        rejected = first["proposal_id"]
        assert self.send("discard", proposal_id=rejected)["status"] == "discarded"
        self.send("accept", rejected=True, proposal_id=rejected)
        proposed = self.quote(1)
        assert proposed["proposal_id"] != rejected
        assert proposed["program_patch"] == [
            {"op": "test", "path": "/settings/limits", "value": {"max_parallel": 1}},
            {"op": "replace", "path": "/settings/limits",
             "value": {"max_parallel": 1, "starts_per_hour": 1}},
        ]
        self.proposal = proposed["proposal_id"]
        self.send("accept", rejected=True, proposal_id=self.proposal, starts_per_hour=60)
        self.send("accept", rejected=True, proposal_id=self.proposal, host_id="wrong")
        self.applied = self.send("accept", proposal_id=self.proposal)
        assert self.applied == proposed | {"status": "applied"}
        assert self.send("accept", proposal_id=self.proposal) == self.applied
        assert self.read("SELECT count(*) FROM mission_steps WHERE entry_kind='program_patch'") == [(1,)]
        assert self.read("SELECT author,author_session FROM definition_versions WHERE decision=?",
                         self.proposal) == [("person", None)]
        self.quote(2, rejected=True)
        print("one person control confirmed while the original wrapper stayed live")

    def recover(self):
        assert self.send("status", proposal_id=self.proposal) == self.applied
        assert self.send("accept", proposal_id=self.proposal) == self.applied
        assert self.read("SELECT count(*) FROM mission_steps WHERE entry_kind='program_patch'") == [(1,)]
        print("confirmed receipt recovered after restart without another control step")

    def reject_start(self):
        self.send("status", rejected=True, proposal_id=self.proposal)
        command = {"request_id": "limited", "host_id": self.host,
                   "expected_revision": self.kept()["revision"], "prompt": "Do not launch."}
        admitted = self.cli("prompt", self.mission, "--json-stdin", body=command)
        assert admitted["state"] == "queued"

        def settled():
            effect = self.cli("request", self.mission, "limited")["effect"]
            return effect if effect and effect["state"] == "failed" else None

        effect = self.eventually(settled, "missing hourly ceiling refusal", 15)
        assert effect["reason"] == "rate", effect
        assert self.read("SELECT count(*) FROM core_tasks") == [(2,)]
        assert len(self.starts()) == 2
        print("the persisted ceiling refused the next start with editing disabled")
