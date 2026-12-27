-- Messages in several scripts, applied after seed.sql. One `é` is composed, one is `e` + U+0301.
UPDATE orchestration_v2_projection_turn_items SET payload_json = json_set(payload_json, '$.text', 'Café CAFÉ café cafe: the naïve résumé. ОШИБКА ошибка Ошибка.') WHERE turn_item_id = 'item-tl-01';
UPDATE orchestration_v2_projection_turn_items SET payload_json = json_set(payload_json, '$.text', '**数据库**的数据已更新。数据

- 🚀 rocket launch 🚀🚀
- `"rocket launch"` 👨‍👩‍👧 ab AB a​b') WHERE turn_item_id = 'item-tl-04';
UPDATE orchestration_v2_projection_turn_items SET payload_json = json_set(payload_json, '$.text', 'İstanbul istanbul STRAẞE straße Straße ΟΔΟΣ οδος οδοσ ǅ ǆ 𐐀 𐐨') WHERE turn_item_id = 'item-tl-12';
UPDATE orchestration_v2_projection_turn_items SET payload_json = json_set(payload_json, '$.text', '[café menu](https://example.com/caf%C3%A9) then caf&eacute; and ca**fé**, ＲＵＳＴ rust.') WHERE turn_item_id = 'item-tl-15';
UPDATE orchestration_v2_projection_turn_items SET payload_json = json_set(payload_json, '$.markdown', '# План

1. Ошибка в базе 数据库
2. Ship the café 🚀') WHERE turn_item_id = 'item-tl-09';
