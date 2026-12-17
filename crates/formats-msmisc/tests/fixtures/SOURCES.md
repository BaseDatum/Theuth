# Test fixtures: origin and licence

Every file is used unchanged; `.gz` files are gzip of the original (unpacked by the tests) to stay under 200 KB.

| File | Origin | Licence |
|---|---|---|
| ascii.msg | msg_parser 0.3.6 crate, `data/ascii.msg` (https://github.com/marirs/msg-parser-rs) | MIT |
| attachment.msg | msg_parser 0.3.6 crate, `data/attachment.msg` | MIT |
| test_email_4.msg | msg_parser 0.3.6 crate, `data/test_email_4.msg` | MIT |
| dist-list.pst.gz | java-libpst `src/test/resources/dist-list.pst` (https://github.com/rjohnsondev/java-libpst), 271 360 bytes unpacked, Unicode PST: 12 folders, an appointment, a contact and a distribution list | Apache-2.0 (the project is dual Apache-2.0 / LGPL; used under Apache-2.0) |
| Empty.pst.gz | outlook-pst-rs, `crates/pst/examples/Empty.pst` (https://github.com/microsoft/outlook-pst-rs), 271 360 bytes unpacked, Unicode PST, no messages | MIT (Microsoft) |
| testV1997.mdb | jetdb `testdata/V1997/testV1997.mdb` (https://github.com/dominion525/jetdb), originally Jackcess `common1V1997.mdb` (https://github.com/spannm/jackcess) | Apache-2.0 |
| jetdb-sample.accdb.gz | jetdb `testdata/jetdb-sample.accdb`, made by the jetdb project with Microsoft Access (ACE12): tblCustomers/tblProducts/tblOrders, two relationships, query qryMonthlySales | MIT OR Apache-2.0 |
| enc_vbaV2003.mdb.gz | jetdb `testdata/enc_vbaV2003.mdb`, made by the jetdb project: password-protected Access 2003 (Jet4) database | MIT OR Apache-2.0 |
| drawing.emf | Pillow `Tests/images/drawing.emf` (https://github.com/python-pillow/Pillow) | MIT-CMU (HPND), Pillow's LICENSE |
| drawing.wmf | Pillow `Tests/images/drawing.wmf` | MIT-CMU (HPND), Pillow's LICENSE |
