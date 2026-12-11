WITH hits AS MATERIALIZED (
    SELECT d.source_kind AS root,d.doc AS passage,d.id,bm25(fts,0,1,0) AS score
    FROM fts JOIN docs d ON d.id=fts.rowid
    WHERE fts MATCH ?7 AND d.kind IN ('chunk','turn') AND d.host=?1 AND (?2='' OR d.project=?2) AND d.at_ms>=?3 AND d.at_ms<?4
), best AS (
    SELECT *, row_number() OVER (PARTITION BY root ORDER BY score,passage) AS pick FROM hits
), lexical AS (
    SELECT root,passage,row_number() OVER (ORDER BY score,root) AS pos FROM best WHERE pick=1
), dense AS (
    SELECT json_extract(value,'$.root') AS root,json_extract(value,'$.doc') AS passage,
           CAST(json_extract(value,'$.rank') AS INTEGER) AS pos FROM json_each(?8)
), roots AS (
    SELECT root FROM lexical UNION SELECT root FROM dense
), fused AS (
    SELECT r.root,
           CASE WHEN l.pos IS NULL OR v.pos<l.pos THEN v.passage ELSE l.passage END AS passage,
           COALESCE(1.0/(60+l.pos),0)+COALESCE(1.0/(60+v.pos),0) AS score
    FROM roots r LEFT JOIN lexical l ON l.root=r.root LEFT JOIN dense v ON v.root=r.root
)
SELECT f.root,d.parent,d.project,d.at_ms,d.text FROM fused f JOIN docs d ON d.doc=f.passage
ORDER BY f.score DESC,d.at_ms DESC,f.root LIMIT ?5 OFFSET ?6
