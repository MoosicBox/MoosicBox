PRAGMA foreign_keys=OFF;
BEGIN TRANSACTION;
CREATE TABLE __moosicbox_schema_migrations(id TEXT NOT NULL,run_on TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),finished_on TEXT,up_checksum VARCHAR(64) NOT NULL,down_checksum VARCHAR(64) NOT NULL,status TEXT NOT NULL,failure_reason TEXT);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-10-13-195407_create_artists','2026-12-27T04:53:20.524','2026-12-27T04:53:20.536','31a500effafa8ca675c357871ff905d63e58e9b2f0e4260c4c88d7b92822c131','8b001354ee86fc6776fecff3ef0d6c073dea6105c04cc8d71630604f59f5a5c1','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-10-13-195702_create_albums','2026-12-27T04:53:20.545','2026-12-27T04:53:20.556','3189f46541c1203c18d88ea98c3a787091a66a6359fbc6e1245bc7455c394efe','9f13f49b5183c0c9fbfa659026b0fd117d93140d58ea594984f869892f188dae','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-10-14-031701_create_tracks','2026-12-27T04:53:20.562','2026-12-27T04:53:20.572','ee0f45ac325c4a53d49950b8349ff1c338c6330d56ab9321ee6976e8b57c5931','78c1ef95ef58ba6782ea7ac3236f087a78342557ecf56539beb4cfa2e8b86bab','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-10-16-194251_create_sessions','2026-12-27T04:53:20.575','2026-12-27T04:53:20.603','65a63f72798231de921fa4697bf71ce365ee2787bcd1ec1c5a99aa490d85d410','6967d4900f24fcbe3eb41580dd9adea95508c87d2f73b1cacfcb705af4f30fa6','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-10-21-224111_create_active_players','2026-12-27T04:53:20.609','2026-12-27T04:53:20.623','f728c1c3abe0df7a849c29300b6902bef559a19405bddd2b1a2419a1255dbb48','aad957ecd35306b44de3bf12219c22874255b9a4ecd439677084c12dd26d2ec8','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-11-06-204816_add_bytes_to_track','2026-12-27T04:53:20.629','2026-12-27T04:53:20.640','28c4fca3656a5c4c94ecbae7cea1c848c9e9478c1ba7864500f557873b87775d','b130e20735d5e15457f938433c1bd2e8b362f34f2b0e90725beb926ef1dff6a8','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-12-14-174159_add_track_sizes','2026-12-27T04:53:20.645','2026-12-27T04:53:20.674','3878e372572a38d02862f7e7434e04e6e56c5f3ce323c9ce1d38c833126b87e6','99f5bed85a2558345067a8a58ea303bdc03d2add2273cd458abbcb1c808335d3','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-12-14-180605_remove_bytes_from_tracks','2026-12-27T04:53:20.679','2026-12-27T04:53:20.691','b130e20735d5e15457f938433c1bd2e8b362f34f2b0e90725beb926ef1dff6a8','28c4fca3656a5c4c94ecbae7cea1c848c9e9478c1ba7864500f557873b87775d','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-12-15-224914_add_metadata_to_track_sizes','2026-12-27T04:53:20.695','2026-12-27T04:53:20.713','012ce1889b981a7557130f0cc9c24e2d238562a1beef2fc60819b4ebcb420395','b2ff7874781e66b0676e01b72ee822f1b140f956dca60575ba0ac5b3b3a6065b','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-12-18-161712_add_file_unique_constraint_to_tracks','2026-12-27T04:53:20.719','2026-12-27T04:53:20.728','14834d31ced7936ed7c9f51ed6b80fc52d81b262f74ec2a20cae480b85944295','bc305a9fceb0ffc473d773d2356d2a21a2908bfb44a72cb043c3194fd7286e27','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-12-18-164600_add_unique_constraint_to_track_sizes','2026-12-27T04:53:20.734','2026-12-27T04:53:20.740','fd637fdef7726074d96ef15fe36a2e32d2e6f6bcb6623152797c7cd78c6410e0','5e44e8b3d343926172da9f291f38120e2da28cdeac2e0f77ee55f27c56ef52fe','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-12-19-041015_fix_unique_constraint_to_track_sizes','2026-12-27T04:53:20.743','2026-12-27T04:53:20.752','66ff4b4909677547d490cc9b1d88a3e1780eaf05f6a3472dc2ede695114994e4','9033e70c0b34070ed29b871220b94677d7169926d378e73d258a195ce1a92631','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-12-19-200823_add_format_to_tracks','2026-12-27T04:53:20.755','2026-12-27T04:53:20.762','ed0b8ce85225f5709fa6f341b2c2a5b330db91e909086314ae66747cc1791d65','aaf39581e9950720cbeffae6c3fd418d0ce28b2b1b3373cca5a754502f2a04b4','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2023-12-23-121641_add_volume_to_sessions','2026-12-27T04:53:20.767','2026-12-27T04:53:20.777','16f62f635ffb2f60e5d863ca3dfaadefbe542da63f27f9a5f46bbaa5d73c2683','7bc4b8e48de0f7b0e9ef39756dd96a070f8aac4314a3ea3c8d095bfb49a5b73c','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-03-184843_add_tidal_config','2026-12-27T04:53:20.785','2026-12-27T04:53:20.796','2bc83ab0e041666df9d02c5a2bd6090c8f7ae56cef7a1799c5c78dae00660aa9','e24d74364d0851705205dbb2252de8cbdafe802d47cf824a9ec1075cc842a0a8','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-05-135538_add_scan_locations','2026-12-27T04:53:20.800','2026-12-27T04:53:20.812','76fbf2e931faed96c0bb6d7ee178fedc4df081a4f06ec2984ad1ca63a805e2c7','0611863325332cea1283196322919843762e12acec86231b5c95c6498d247ebe','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-05-172941_add_source_to_tacks','2026-12-27T04:53:20.818','2026-12-27T04:53:20.831','ea91c719d984aa521273f87961433dcbe418225b8664dc96dc59b2e12cc96b68','336f77e6cdbd14c23c3ae5f3ea7f6a18e3920478679a34171e036ef02530132f','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-05-232638_add_source_to_tracks_unique_constraint','2026-12-27T04:53:20.836','2026-12-27T04:53:20.848','1775db70ddcd773e7325686af6f4d9128735779ad908050b50cdee0583f6ed1c','9033e70c0b34070ed29b871220b94677d7169926d378e73d258a195ce1a92631','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-06-143752_add_tidal_id_to_tables','2026-12-27T04:53:20.852','2026-12-27T04:53:20.875','757087ea390a92a10c43b7214ddbe0e2b306ecf0de53c0101af9ebfcf2e2bf86','2e3de8abf19e2b69d86dd96440713823d201730ab99bb153271cf4a10cc1c286','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-09-162744_dedup_albums','2026-12-27T04:53:20.880','2026-12-27T04:53:20.884','4c3f03089943d7c0c461455399a264f95bdbd6066cb2fd00a0ae7e99ed641f3d','fa654765f57deb3715d22102c3d3b8896937f8c6051743908e631a12872cd77b','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-15-203715_add_qobuz_id_to_tables','2026-12-27T04:53:20.888','2026-12-27T04:53:20.909','fe92d36ee63c1f4f848058c62adb183334545b0582de3d0161c6b89888986d8c','51bfede748165bb8680485bd9d85d537fbb8902238aa5059c106e05ee32ba32d','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-16-003003_update_qobuz_config_table','2026-12-27T04:53:20.913','2026-12-27T04:53:20.920','9d5bb3a591c60f40fe3af6ed9753ca65a16e3c0d45c0ed954c94b63da47bb539','e87c0abb4b2db5b8f7e1c96247bcb0488d09e303ae9c09fbdeea3e45e3381440','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-16-003004_add_qobuz_bundles_table','2026-12-27T04:53:20.924','2026-12-27T04:53:20.932','8ce9889abbc5bdb3fc2592088c9fd7350577cee305afd65c1430f7e746cccdd3','bb24c71d2baf96059c6675c2d77e8fd8b44a01e414f02477a5c5d169d2f1d354','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-16-003005_add_qobuz_bundle_secrets_table','2026-12-27T04:53:20.936','2026-12-27T04:53:20.952','e40a017b2094582d98ddc286ac390d1bf38b8ba00a28b6dca8dcbc0f7ae62d51','2998372aefe00cece87bf8c5cc13836b4fe68b4249752e826bd1a3c580e4b837','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-17-193912_add_client_id_to_tidal_config','2026-12-27T04:53:20.956','2026-12-27T04:53:20.963','1d864dc21c6f77849c70c2b91c78c490d47578f28ef571bd495bdbca05c1d5d1','7812ff871bb0c9de49f19a4064499090efee1c66ccd2edbe47100f0e753d4924','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-22-235809_add_differing_track_type_columns_to_session_playlist_tracks_table','2026-12-27T04:53:20.970','2026-12-27T04:53:21.003','7628ce92cc84f7c468e893c0fc3deb60a6440436910b6e7f51f0258b864aa4c2','1228c4afdcd7c4e7b14e6f3485d2d3cb13bbea147d2c6a66e44bef27cec6fbd8','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-26-200343_fix_qobuz_id_on_albums_table','2026-12-27T04:53:21.009','2026-12-27T04:53:21.043','f450b2ef85f673d1067d77a631ca6f153a19d37b9b6b6ef04fb9f3a1c471c060','ccb7fe9ed31afcab4d2ade989dc8756fb5d909c15635735ad1fefd87bdf55889','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-26-222300_dedup_albums','2026-12-27T04:53:21.047','2026-12-27T04:53:21.052','b753e547e719886426cb94a5a6b92c3497555161885d52ec6413d74f1c5e15ad','fa654765f57deb3715d22102c3d3b8896937f8c6051743908e631a12872cd77b','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-01-26-222309_add_unique_constraint_to_albums','2026-12-27T04:53:21.059','2026-12-27T04:53:21.070','06c15a6c6371b5857f5e0144eda7f2ba7184078838900a717eb4e12131959057','237a864c6e7c0aa2dd1bd1581735d60e114d0eda64016a4e594575da73c63b4a','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-02-06-014848_drop_not_null_constraint_from_track_sizes_bytes','2026-12-27T04:53:21.076','2026-12-27T04:53:21.103','204ebb18e18d52f1171b1e04630e4de9e8ddad40bdad9719fff66c3b90f78385','5dab63b761c45ed2c56ceca55b7f7aa5971b2866a7881f62f47c9eaf833a98be','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-02-06-232059_add_download_tables','2026-12-27T04:53:21.110','2026-12-27T04:53:21.125','b39faf709abbb7b14b28cdfeb0652c0e38628f89d2cf9564c4e4061d3860e4c1','3dfa1218ae585ef907c111ff84bc9440a4c02d26045a8125e4eecbb1a3f17dcf','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-02-28-223347_fix_albums_unique_constraint','2026-12-27T04:53:21.129','2026-12-27T04:53:21.149','bd1a3a5b674d54b2648036c2c60ed0381158c1fcaea762f97f5e9d0a167554fc','4d10956794a9f4460a0a383cb2ed13042619b4a3897b055263d043b3d4ce1188','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-07-10-003003_add_yt_config_table','2026-12-27T04:53:21.154','2026-12-27T04:53:21.164','4874fd4c53e51059258f7fcd1df348fa5159553f2e85dd83e217666b8f094561','20fe48584e9442a1cca900e59d28f2dc01f55e6584f950d958cf7673382b2ae4','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-07-11-003003_update_session_playlist_tracks_track_id_type','2026-12-27T04:53:21.170','2026-12-27T04:53:21.195','4d28621e5aa989dd532285f477ec589b571f5cdbe2c73a5c274d2025292c590e','58c6d38b178c2131706b26e2a34653dec89939550c243286d8cb3c47b21efaeb','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-07-20-172941_add_artist_album_track_to_download_tasks','2026-12-27T04:53:21.199','2026-12-27T04:53:21.226','8f8d99a2bd4e11340747d4a1591c38c0d8e2d6ecad879e3668714a826d8996b4','4cb50ff2b4bae00389265e57415ae50cd6c076a040660d93d1ff7cc957f35d8a','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-08-06-160307_create_audio_zone_sessions','2026-12-27T04:53:21.230','2026-12-27T04:53:21.242','aeb0d21e08d23481b3b142deb866738cdc8e5d64e436b65826e033f9f4b9ef8b','4ad847edb52b5f2e2ad8b47d55a83905a2fc26732fa44a4a067a86f2ed72eec5','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-08-07-200823_add_audio_zone_id_to_sessions','2026-12-27T04:53:21.246','2026-12-27T04:53:21.255','8cacd5356175448ccd3d532d99c6d5c49a31bbfc912a6a820a20206cf6eeeaae','d8799dd7b22188fe694ed0a15806f7c2c208de54cf4a15a3bf30596284dcec69','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-08-13-200823_add_playback_target_connection_id_and_output_id_to_sessions','2026-12-27T04:53:21.264','2026-12-27T04:53:21.289','80da988d786f8f20653ca5ec51781eaea73c75ec62242ef0b5125dfc6080b45a','b47ec41f5a13109608aa6ec0322f8e833dc96f611ef18464c9729e34969be7f4','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-15-222757_add_download_locations_table','2026-12-27T04:53:21.294','2026-12-27T04:53:21.310','a08b38e024d6597d163e15ac336d40d342b52167985ae9e7e2595409f13da2b4','2b5bf09c65477ece392415ddda355f2f7445f3a440705ec5dd2b2b5f240b4184','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-16-113743_fix_ids_on_download_tasks_table','2026-12-27T04:53:21.313','2026-12-27T04:53:21.381','f5a0d652582766fa2c4284534da75ff8e6774acc96c00c6c90643f6693f5a620','1b5ad601644ae354c02549d5f7c937c6f4576e15bcd97859b43a82c094d284bb','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-21-130720_set_journal_mode_to_wal','2026-12-27T04:53:21.386','2026-12-27T04:53:21.392','03ae03f6181900a4b515a4f92437ecc1cd465fa110c08035b77e0bd77ceed610','5f590945053f99208def66633035b1d9d61b3ec49b95719044cafd0bb8bfd4dd','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2025-05-31-110603_update_api_source_id_structure','2026-12-27T04:53:21.397','2026-12-27T04:53:21.426','a3ff1df1ee80ad7af0f69191c81265a4bbc22d9cc0a949e9913098abf490a68c','6672a53632b4c19001de438d587f2e8a43a5cedb38dcea2a5e7af37ddaac9f69','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2025-06-03-211603_cache_api_sources_on_tables','2026-12-27T04:53:21.428','2026-12-27T04:53:21.437','f8a45e1236f745eccb9361457b57f85f66102a519963c1af9c57d08a8ebf4d29','f1d17754792de8ed468698dd2ecdfa4a5cd7fa9dd5e52de8d51cbf9e5775c776','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-03-120000_add_repeat_mode_to_sessions','2026-12-27T04:53:21.439','2026-12-27T04:53:21.442','12af10fc2f4019ab177464e8656ca2e089695e1d894b5e331ef65cd9a78d7257','7a6e2a80f0439af892ff402ee21f42ef030783d1fb17175d53219a8899398393','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-120000_create_play_history','2026-12-27T04:53:21.444','2026-12-27T04:53:21.449','354716c8f9376487743ed16e1fd1b1a77359726911f3b7d84f021c8fc05f2dc0','aecc5ddf9f5221cdcb74646ebdcc66511348cb191b220fd19e8e783046b4178e','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-130000_create_playlists','2026-12-27T04:53:21.450','2026-12-27T04:53:21.456','21bae2efc7aba0eaaf54b081ace70a253df3e7148b88cd1450024a260ce56f28','1bde8ea14ed2ec695ec27a1cdc36ac774d3ec0026a3dc565df27da3d05749f25','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-140000_create_liked_tracks','2026-12-27T04:53:21.460','2026-12-27T04:53:21.464','55c32792b08fca14e25b4759930bd34a255f2dfdbe38ac8fccdc4c7f5e770f8f','75b9b2b5ecdf7d0f4ec74f91db992609f29c81dc40d962198b73bf7f67c894c8','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-150000_rename_scan_location_origins','2026-12-27T04:53:21.466','2026-12-27T04:53:21.468','67e4c89d6b8e3344bec1e011597c5a6bd528d23bb7387e51a6e4ef1e11827275','a49f975f4933189f46f8013aac5c456281e0b163f3aece7afd5a98eaf1a58570','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-160000_create_tidal_playback_client','2026-12-27T04:53:21.470','2026-12-27T04:53:21.476','3ef4f16af5c1aff3c1ed55dc34df4e3510423cc2ae2226c4fca7e437555a904d','8a49516593807b07711fb69eb6bedbdf2ffbf0ca0da617a7ac43eeae805888ce','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-170000_add_explicit_to_tracks_and_albums','2026-12-27T04:53:21.479','2026-12-27T04:53:21.486','2f48cc4840203cd172f4156c5dac6e6ed67da28637a6c4b407ba71ce3ef360a3','6be3bc3bbda51aa53a539ea0bdbb772b23c468b68b05da737a54d1c411299c38','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-170000_add_shuffle_to_sessions','2026-12-27T04:53:21.487','2026-12-27T04:53:21.490','72de1f0a4cc9932898b32801343fdcbaf7e39b78dc5657371d870e81d1e381bb','4131b64fff65674c9ab094aa96604788f6add70833dc3055071bcb584cb16a2c','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-170000_create_downloader_settings','2026-12-27T04:53:21.492','2026-12-27T04:53:21.494','66f8874d4f5ffcf061820b8c1868c0bf7b07d45fe49c47b3df4fdfb63d1fbc50','3c84f88176873dc073da8a8719628e889d5191a88ab014532b6126e7c6e4334a','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-180000_create_scan_settings','2026-12-27T04:53:21.495','2026-12-27T04:53:21.497','77e241e36400065f1b13d83c5cdbc0e40da49deed01c1ef87e017ec2d40d8ddd','0f9558f37cb9233df36b1961bd6b4fba0f640cd05f9583d90b885a9b50c2d511','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-183000_add_hidden_to_artists_albums_and_tracks','2026-12-27T04:53:21.500','2026-12-27T04:53:21.507','e82e8a4778e108ff477b9a6529527c1acb93c474e3d099d4cd5b3bab1627137b','f40168d502572cb6a8ab92186c5c094ecc13c6e206e80b8daf7531bc3f615533','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-05-120000_create_session_schedules','2026-12-27T04:53:21.509','2026-12-27T04:53:21.513','65a3fbc2619820caa784f8f1d27aa5da51ba2ce8a01945a9c9c24dfe94a8bcec','db24d9bc349f3a76d450973dfca46b524ca6738da46cb80eca80dfd69ba7ce22','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-05-180000_add_repeat_and_alarm_to_session_schedules','2026-12-27T04:53:21.515','2026-12-27T04:53:21.534','ff751ef2bb6734bd6039d5b97133105638d3deaac5fa0845be1dfb883b38f327','49be3940f42690725d6bafaa699529d12a6a6433ff247c64087f7d079236a8dc','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-05-180100_create_session_schedule_runs','2026-12-27T04:53:21.538','2026-12-27T04:53:21.545','501e77fcd2c67dabef17c8098d5348c738f7446e10b4c4ab04476dc4a43231da','eda59392b5d91cd8f40ed0abd883529abd3d7274474b06b582627a635c9a2185','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-05-200000_add_missing_since_to_artists_albums_and_tracks','2026-12-27T04:53:21.547','2026-12-27T04:53:21.556','3f43a865834a7532e0fd23952fdab80ea163afa2adafb67206141ca8fdd9ee6c','90a240821e848a0314e5d1a2d9fc58178326e1ae2e2dbe9560280b1497cc1500','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-05-200100_create_excluded_files','2026-12-27T04:53:21.558','2026-12-27T04:53:21.563','a410720ac6652f93dd4a37180f1a1c3242c1e679bc39614e83b0b1800237a20f','4290c2eca11dd51d219fccccf0ebe794075592343fb2ee1f604fd63b0abebacb','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-06-120000_drop_yt_config_table','2026-12-27T04:53:21.565','2026-12-27T04:53:21.569','8a83b5e66fc6491e49862d5daba3a1dd9120ac3760b50cd3c3a3cc1f84dfec92','4874fd4c53e51059258f7fcd1df348fa5159553f2e85dd83e217666b8f094561','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-06-130000_rename_download_task_qualities','2026-12-27T04:53:21.572','2026-12-27T04:53:21.574','fa940ec751fdc1810be1791ebb73286d792f7dc1c18cd17711597e3f33ce0a69','4ff248ed8394aeeb40c4bed0ddff56c65692a4598ac3c3c7b4117884879934ad','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-06-140000_create_video_library','2026-12-27T04:53:21.575','2026-12-27T04:53:21.591','bc8a5b44a8390155561fce4c4291464d01d7052215f5db6a182e9deb53b312c5','cb27916f6b7c6cbaab8c92850ec03af1f0fda309888db4e09ab907c3857e84db','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-06-150000_store_media_items','2026-12-27T04:53:21.594','2026-12-27T04:53:21.629','d4acbf6edf54fc05d4ce4f38332a05aba828c7d4e35c6f3319fd806682a728df','0c2ba6bde5d81fa49dbd8bdcbead2ac596eb9e52284b59c3d6ac38c2b27784bb','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-06-150100_add_media_quality_to_sessions','2026-12-27T04:53:21.631','2026-12-27T04:53:21.639','6abcbb8039d6e0421a087f5b9e74fcaf81db9bfc2cf56d85602f6a58a083f991','f2b1f53a35998907c09f43a41a02e3d352518bba89fb3a12ecf6813e02875e04','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-06-160000_create_youtube_config','2026-12-27T04:53:21.641','2026-12-27T04:53:21.644','d491482ecb303b33401bab9e945ace24c609dc9f8d78567a1eb6511df1d8cdf0','da3491549544df91d9706128141c4de6df69d85481448bbe5bd0bcd941187bf7','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-07-120000_add_youtube_account_sync','2026-12-27T04:53:21.646','2026-12-27T04:53:21.652','64cf99002e73dbccca589261d8a6b4815635f87bad40f0dc833df747a047ec81','7a627f317931031837d2660c442c5af031b600bb57d9ae3d11b7fd94d9f21418','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-07-130000_add_video_downloads','2026-12-27T04:53:21.654','2026-12-27T04:53:21.667','b7324e216a565b8754206d3cb38c739a79b4986b796c153c59a56a5df0515af4','660789501dec601d8536e8f145127c0268420981488ec46fcbb74bb25f0f5916','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-07-200000_add_youtube_auth_health','2026-12-27T04:53:21.669','2026-12-27T04:53:21.673','aa74b9e06664d479edbb4339325165c8948eb93f424cc83fa5c402b52ff04eb6','0152657295e8284145faa2b99e04fe0c26cd2488363c919ad3effe6a6dd9af86','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-07-210000_add_youtube_account_client','2026-12-27T04:53:21.674','2026-12-27T04:53:21.677','72cb3640d5417c4aac464c455c43f5a12bf35b2ef59efde0dbef47376bb02014','7b1fde77fe5288e4912125122c414716b884b5b224e2fe71f0e6cbb95034b5cc','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-08-120000_add_download_task_errors','2026-12-27T04:53:21.679','2026-12-27T04:53:21.682','3b92d1a9798e88e1d4ea693159e311204a097e4adde70e3e025a0203bd20981b','bc48ee82f64d6ef8a09ae3ef2305d6013ecd0a6ccee44a4cc8cca8e30b26d3d5','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-26-120000_add_download_task_outcomes','2026-12-27T04:53:21.685','2026-12-27T04:53:21.690','ca5d5f2ab43840ffebcbee8c4c2051a53adecc818a5d874cbf83ed3cabc5466a','607fc26a69643518190eed101ea87b0477b493e18be1cc64b3ce66f55b69ed27','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-26-180000_add_download_files','2026-12-27T04:53:21.691','2026-12-27T04:53:21.694','addb43deede9bfdaac131b9fd10e90cdb3534b4fb9aaad3132669fcc9d1902f1','68573a3801741fbea7c86c309d7b3cc7527865a4146f67de34b3f5a709254a19','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-26-190000_create_scan_issues','2026-12-27T04:53:21.695','2026-12-27T04:53:21.699','ed0b1befdc570a077fb98ca733e5a48fac32d34c86892561d6c0c65313448a14','8afc89e7e167eac8dd026ea74d43abfc7fb468e68f28b0985d583014aca6c8b7','completed',NULL);
CREATE TABLE artists (
    id INTEGER PRIMARY KEY NOT NULL,
    title TEXT NOT NULL,
    cover TEXT
, api_sources VARCHAR(256) NOT NULL DEFAULT '[]', hidden INTEGER NOT NULL DEFAULT 0, missing_since TEXT DEFAULT NULL);
INSERT INTO artists VALUES(1,'An Artist',NULL,'[]',0,NULL);
CREATE TABLE albums (
    id INTEGER PRIMARY KEY NOT NULL,
    artist_id INTEGER NOT NULL,
    title TEXT NOT NULL,
    date_released TEXT,
    date_added TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f','now')),
    artwork TEXT,
    directory TEXT,
    blur INTEGER NOT NULL DEFAULT 0, api_sources VARCHAR(256) NOT NULL DEFAULT '[]', explicit INTEGER NOT NULL DEFAULT 0, hidden INTEGER NOT NULL DEFAULT 0, missing_since TEXT DEFAULT NULL,
    FOREIGN KEY (artist_id) REFERENCES artists(id)
);
INSERT INTO albums VALUES(1,1,'An Album',NULL,'2026-12-27T04:53:21.702',NULL,NULL,0,'[]',0,0,NULL);
CREATE TABLE tracks (
    id INTEGER PRIMARY KEY NOT NULL,
    album_id INTEGER NOT NULL,
    `number` INTEGER NOT NULL,
    title TEXT NOT NULL,
    duration REAL NOT NULL,
    `file` TEXT, format VARCHAR(64) NOT NULL DEFAULT 'SOURCE', source VARCHAR(64) NOT NULL DEFAULT 'LOCAL', api_sources VARCHAR(256) NOT NULL DEFAULT '[]', explicit INTEGER NOT NULL DEFAULT 0, hidden INTEGER NOT NULL DEFAULT 0, missing_since TEXT DEFAULT NULL,
    FOREIGN KEY (album_id) REFERENCES albums(id)
);
INSERT INTO tracks VALUES(1,1,1,'First',60.0,'/music/1.flac','SOURCE','LOCAL','[]',0,0,NULL);
INSERT INTO tracks VALUES(2,1,2,'Second',60.0,'/music/2.flac','SOURCE','LOCAL','[]',0,0,NULL);
CREATE TABLE session_playlists (
    id INTEGER PRIMARY KEY NOT NULL
);
CREATE TABLE sessions (
    id INTEGER PRIMARY KEY NOT NULL,
    session_playlist_id INTEGER NOT NULL,
    name TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 0,
    playing INTEGER NOT NULL DEFAULT 0,
    position INTEGER,
    seek INTEGER, volume REAL NOT NULL DEFAULT 1, audio_zone_id INTEGER DEFAULT NULL, playback_target VARCHAR(128) DEFAULT NULL, connection_id VARCHAR(128) DEFAULT NULL, output_id VARCHAR(128) DEFAULT NULL, repeat_mode TEXT NOT NULL DEFAULT 'OFF', shuffle TEXT, audio_quality VARCHAR(16) NOT NULL DEFAULT 'HIGHEST', video_quality VARCHAR(32) NOT NULL DEFAULT 'NONE',
    FOREIGN KEY (session_playlist_id) REFERENCES session_playlists(id)
);
CREATE TABLE active_players (
    id INTEGER PRIMARY KEY NOT NULL,
    session_id INTEGER NOT NULL,
    player_id INTEGER NOT NULL,
    created TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    updated TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    FOREIGN KEY (player_id) REFERENCES players(id),
    FOREIGN KEY (session_id) REFERENCES sessions(id)
);
CREATE TABLE track_sizes (
    id INTEGER PRIMARY KEY NOT NULL,
    track_id INTEGER NOT NULL,
    format VARCHAR(64) NOT NULL,
    created TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    updated TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
, audio_bitrate INTEGER DEFAULT NULL, overall_bitrate INTEGER DEFAULT NULL, bit_depth INTEGER DEFAULT NULL, sample_rate INTEGER DEFAULT NULL, channels INTEGER DEFAULT NULL, bytes INTEGER DEFAULT NULL);
CREATE TABLE tidal_config (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `access_token` TEXT NOT NULL,
    `refresh_token` TEXT NOT NULL,
    `client_name` VARCHAR(128) NOT NULL,
    `expires_in` INTEGER NOT NULL,
    `issued_at` INTEGER NOT NULL DEFAULT (strftime('%s', 'now') * 1000),
    `scope` VARCHAR(128) NOT NULL,
    `token_type` VARCHAR(128) NOT NULL,
    `user` TEXT NOT NULL,
    `user_id` INTEGER NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
, client_id VARCHAR(64) NOT NULL DEFAULT '');
CREATE TABLE scan_locations (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `origin` VARCHAR(128) NOT NULL,
    `path` TEXT DEFAULT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE qobuz_config (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `access_token` VARCHAR(256) NOT NULL,
    `user_id` INTEGER NOT NULL,
    `user_email` VARCHAR(256) NOT NULL,
    `user_public_id` VARCHAR(256) NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE qobuz_bundles (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `bundle_version` VARCHAR(32) NOT NULL,
    `app_id` VARCHAR(32) NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE qobuz_bundle_secrets (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `qobuz_bundle_id` INTEGER NOT NULL,
    `timezone` VARCHAR(32) NOT NULL,
    `secret` VARCHAR(32) NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    FOREIGN KEY (qobuz_bundle_id) REFERENCES qobuz_bundles(id)
);
CREATE TABLE download_tasks (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `state` VARCHAR(32) NOT NULL DEFAULT 'PENDING',
    `type` VARCHAR(32) NOT NULL,
    `source` VARCHAR(32) DEFAULT NULL,
    `quality` VARCHAR(32) DEFAULT NULL,
    `file_path` VARCHAR(1024) NOT NULL,
    `total_bytes` INTEGER DEFAULT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
, artist VARCHAR(256) DEFAULT NULL, album VARCHAR(256) DEFAULT NULL, track VARCHAR(256) DEFAULT NULL, contains_cover INTEGER NOT NULL DEFAULT 0, artist_id VARCHAR(64) DEFAULT NULL, album_id VARCHAR(64) DEFAULT NULL, track_id VARCHAR(64) DEFAULT NULL, `video_id` VARCHAR(64) DEFAULT NULL, `video` VARCHAR(256) DEFAULT NULL, `channel_id` VARCHAR(64) DEFAULT NULL, `channel` VARCHAR(256) DEFAULT NULL, `error` TEXT DEFAULT NULL, `outcome` TEXT DEFAULT NULL);
CREATE TABLE audio_zone_sessions (
    audio_zone_id INTEGER NOT NULL,
    session_id INTEGER NOT NULL,
    created TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    updated TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE download_locations (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `path` TEXT DEFAULT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE api_sources (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    entity_type VARCHAR(32) NOT NULL, -- 'tracks', 'albums', or 'artists'
    entity_id INTEGER NOT NULL,
    source TEXT NOT NULL,      -- 'Tidal' or 'Qobuz'
    source_id TEXT NOT NULL,
    UNIQUE(entity_type, entity_id, source)
);
CREATE TABLE playlists (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `name` TEXT NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE tidal_playback_client (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `client_id` TEXT NOT NULL,
    `client_secret` TEXT,
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE downloader_settings (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `download_album_cover` INTEGER NOT NULL DEFAULT 1,
    `download_artist_cover` INTEGER NOT NULL DEFAULT 1,
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE scan_settings (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `auto_scan` INTEGER NOT NULL DEFAULT 0,
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE session_schedules (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `session_id` INTEGER NOT NULL,
    `action` VARCHAR(16) NOT NULL,
    `run_at` INTEGER,
    "media" TEXT,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
, `time_zone` TEXT, `repeat_days` TEXT, `repeat_hour` INTEGER, `repeat_minute` INTEGER, `fade_in_seconds` INTEGER, `stop_after_minutes` INTEGER);
CREATE TABLE session_schedule_runs (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `session_id` INTEGER NOT NULL,
    `schedule_id` INTEGER NOT NULL,
    `action` VARCHAR(16) NOT NULL,
    `due_at` INTEGER NOT NULL,
    `ran_at` INTEGER NOT NULL,
    `result` VARCHAR(16) NOT NULL,
    `error` TEXT
);
CREATE TABLE excluded_files (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `path` TEXT NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE channels (
    `id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    `title` TEXT NOT NULL,
    `handle` TEXT,
    `description` TEXT,
    `thumbnails` TEXT NOT NULL DEFAULT '[]',
    `banner` TEXT,
    `subscriber_count` INTEGER,
    `source` TEXT NOT NULL,
    `api_sources` TEXT NOT NULL DEFAULT '[]',
    `hidden` INTEGER NOT NULL DEFAULT 0,
    `saved` INTEGER NOT NULL DEFAULT 0,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE videos (
    `id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    `title` TEXT NOT NULL,
    `duration` REAL NOT NULL DEFAULT 0,
    `channel_id` INTEGER,
    `channel_title` TEXT,
    `published_at` TEXT,
    `description` TEXT,
    `thumbnails` TEXT NOT NULL DEFAULT '[]',
    `view_count` INTEGER,
    `is_live` INTEGER NOT NULL DEFAULT 0,
    `source` TEXT NOT NULL,
    `api_sources` TEXT NOT NULL DEFAULT '[]',
    `hidden` INTEGER NOT NULL DEFAULT 0,
    `saved` INTEGER NOT NULL DEFAULT 0,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
, `file` TEXT);
CREATE TABLE video_playlists (
    `id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    `title` TEXT NOT NULL,
    `description` TEXT,
    `owner_channel_id` INTEGER,
    `owner_channel_title` TEXT,
    `item_count` INTEGER,
    `thumbnails` TEXT NOT NULL DEFAULT '[]',
    `source` TEXT NOT NULL,
    `api_sources` TEXT NOT NULL DEFAULT '[]',
    `hidden` INTEGER NOT NULL DEFAULT 0,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE video_playlist_items (
    `playlist_id` INTEGER NOT NULL,
    `video_id` INTEGER NOT NULL,
    `position` INTEGER NOT NULL,
    PRIMARY KEY (`playlist_id`, `position`)
);
CREATE TABLE session_playlist_items (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `session_playlist_id` INTEGER NOT NULL,
    `media_type` VARCHAR(16) NOT NULL,
    `media_id` TEXT NOT NULL,
    `api_source` VARCHAR(64) NOT NULL,
    `data` TEXT NOT NULL,
    FOREIGN KEY (session_playlist_id) REFERENCES session_playlists(id)
);
CREATE TABLE playlist_items (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `playlist_id` INTEGER NOT NULL,
    `media_type` VARCHAR(16) NOT NULL,
    `media_id` TEXT NOT NULL,
    `api_source` VARCHAR(64) NOT NULL,
    `duration` REAL NOT NULL DEFAULT 0,
    `data` TEXT NOT NULL
);
CREATE TABLE liked_items (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `media_type` VARCHAR(16) NOT NULL,
    `media_id` TEXT NOT NULL,
    `api_source` VARCHAR(64) NOT NULL,
    `data` TEXT NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE IF NOT EXISTS "play_history" (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `session_id` INTEGER NOT NULL,
    `media_type` VARCHAR(16) NOT NULL,
    `media_id` TEXT NOT NULL,
    `api_source` VARCHAR(64) NOT NULL,
    `data` TEXT NOT NULL,
    `played_at` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE youtube_config (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `auth_mode` TEXT,
    `cookies` TEXT,
    `po_token` TEXT,
    `preferred_audio_format` TEXT,
    `ytdlp_provisioning` TEXT,
    `extract_timeout_secs` INTEGER,
    `max_concurrent_extractions` INTEGER,
    `player_clients` TEXT,
    `min_request_interval_ms` INTEGER,
    `max_retries` INTEGER,
    `oauth_access_token` TEXT,
    `oauth_refresh_token` TEXT,
    `oauth_token_type` TEXT,
    `oauth_expires_at` INTEGER,
    `visitor_data` TEXT,
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
, `sync_interval_secs` INTEGER, `last_synced_at` INTEGER, `auth_health` TEXT, `account_client` TEXT);
CREATE TABLE youtube_synced_items (
    `kind` TEXT NOT NULL,
    `youtube_id` TEXT NOT NULL,
    PRIMARY KEY (`kind`, `youtube_id`)
);
CREATE TABLE download_files (
    `path` TEXT NOT NULL PRIMARY KEY,
    `source` TEXT NOT NULL,
    `track_id` TEXT NOT NULL
);
CREATE TABLE scan_issues (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `path` TEXT NOT NULL,
    `kind` VARCHAR(16) NOT NULL,
    `reason` TEXT NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
DELETE FROM sqlite_sequence;
INSERT INTO sqlite_sequence VALUES('api_sources',0);
CREATE UNIQUE INDEX ux_track_sizes_props ON track_sizes(
    track_id,
    ifnull(`format`, ''),
    ifnull(`audio_bitrate`, 0),
    ifnull(`overall_bitrate`, 0),
    ifnull(`bit_depth`, 0),
    ifnull(`sample_rate`, 0),
    ifnull(`channels`, 0)
);
CREATE UNIQUE INDEX ux_scan_locations ON scan_locations(
    origin,
    ifnull(`path`, '')
);
CREATE UNIQUE INDEX ux_albums ON albums(
    `artist_id`,
    `title`
);
CREATE UNIQUE INDEX ux_audio_zone_sessions_props ON audio_zone_sessions(
    audio_zone_id,
    session_id
);
CREATE UNIQUE INDEX ux_download_locations ON download_locations(
    ifnull(`path`, '')
);
CREATE UNIQUE INDEX ux_download_tasks ON download_tasks(
    `type`,
    ifnull(`track_id`, 0),
    ifnull(`album_id`, 0),
    ifnull(`source`, ''),
    ifnull(`quality`, ''),
    `file_path`,
    ifnull(`total_bytes`, 0)
);
CREATE UNIQUE INDEX ux_tracks_file ON tracks(
    ifnull(`file`, ''),
    `album_id`,
    `title`,
    `duration`,
    `number`,
    ifnull(`format`, ''),
    `source`
);
CREATE INDEX idx_api_sources_entity ON api_sources(entity_type, entity_id);
CREATE INDEX idx_api_sources_source ON api_sources(source, source_id);
CREATE UNIQUE INDEX ux_session_schedules ON session_schedules(`session_id`, `action`);
CREATE INDEX ix_session_schedule_runs_session_id ON session_schedule_runs(`session_id`);
CREATE UNIQUE INDEX ux_excluded_files_path ON excluded_files(`path`);
CREATE INDEX ix_videos_channel ON videos(`channel_id`);
CREATE INDEX ix_video_playlists_owner ON video_playlists(`owner_channel_id`);
CREATE INDEX ix_video_playlist_items_video ON video_playlist_items(`video_id`);
CREATE INDEX ix_session_playlist_items_playlist ON session_playlist_items(`session_playlist_id`, `id`);
CREATE INDEX ix_playlist_items_playlist ON playlist_items(`playlist_id`, `id`);
CREATE UNIQUE INDEX ux_liked_items ON liked_items(`api_source`, `media_type`, `media_id`);
CREATE INDEX ix_play_history_session ON play_history(`session_id`, `id`);
CREATE UNIQUE INDEX ux_scan_issues_path ON scan_issues(`path`);
COMMIT;
