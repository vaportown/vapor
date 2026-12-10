-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: FSL-1.1-MIT

-- A small group of checked, independent first stays is written as one set.
-- The temporary table belongs to the repair connection, outside the durable schema.
INSERT INTO mission_actors(id,parent,status,outcome,definition_hash,prompt_ref,project,origin_host,
                          created,updated,ended_at,title,title_source,origin)
SELECT mission,'root',CASE WHEN outcome IS NULL THEN 'active' ELSE 'ended' END,outcome,
       'core/default.1',child,project,host,created,updated,
       CASE WHEN outcome IS NOT NULL THEN updated END,title,title_source,'{"by":"rule","via":"repair"}'
FROM temp.shadow_first_stays;
INSERT INTO mission_children(mission,name,child,kind,rule,generation,status,exit_reason,pid,role)
SELECT mission,'main',child,'session','adopted',1,status,outcome,pid,'main' FROM temp.shadow_first_stays;
INSERT INTO mission_child_stays(child,mission,name,from_log_seq,generation,joined_at,joined_by)
SELECT child,mission,'main',0,1,created,'repair' FROM temp.shadow_first_stays;
INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,last_at)
SELECT mission,'normal','kernel/started','mission.started','kernel','kernel','mission/'||mission,
       json_object('adopted',child),created,created FROM temp.shadow_first_stays;
UPDATE mission_mailbox SET ready=seq WHERE (mission,key) IN
    (SELECT mission,'kernel/started' FROM temp.shadow_first_stays);
