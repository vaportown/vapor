-- Only an already purged local cycle qualifies as evidence. This query
-- cannot initiate a purge or infer permission from a timestamp alone.
SELECT 1
  FROM file_manifest AS f
  JOIN file_trash AS t ON t.file_id=f.id AND t.cycle=f.trash_cycle
 WHERE f.id=?1 AND t.cycle=?2 AND json_extract(f.metadata,'$.sha256')=?3 AND f.bytes=?4
   AND t.notice_id IS NOT NULL AND length(t.notice_id)>0 AND t.noticed_at>=t.at
   AND f.purged_at-t.at>=30*86400 AND f.purged_at-t.noticed_at>=7*86400
   AND (t.rule IS NULL OR EXISTS(
     SELECT 1 FROM file_retention_rule WHERE name=t.rule AND enabled=1
   ))
   AND EXISTS(SELECT 1 FROM file_purge_pause WHERE singleton=1 AND paused_through IS NULL)
   AND NOT EXISTS(SELECT 1 FROM file_holder WHERE file_id=f.id AND active=1)
   AND NOT EXISTS(SELECT 1 FROM file_pin WHERE file_id=f.id)
