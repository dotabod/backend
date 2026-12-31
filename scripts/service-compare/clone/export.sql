-- Copies the tables that the services use. Tokens, email addresses, payment IDs and passwords are
-- replaced here, on the server, so they never leave it.
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
\echo '-- snapshot'
SELECT '-- taken at ' || now();

\echo 'COPY public.users (id, "displayName", email, created_at, updated_at, mmr, "steam32Id", followers, stream_delay, name, stream_online, stream_start_date, beta_tester, locale, kick, youtube, pro_expiration, "currentViewers", "hideFromLeaderboard", "lastStreamCheck", "streamPlatform", "twitchUsername", "kickUsername", "streamCategory", "streamStartedAt", "streamTitle", "youtubeChannelId", banned_at, banned_by) FROM stdin;'
COPY (SELECT id, "displayName", 'user-' || id || '@example.invalid', created_at, updated_at, mmr, "steam32Id", followers, stream_delay, name, stream_online, stream_start_date, beta_tester, locale, kick, youtube, pro_expiration, "currentViewers", "hideFromLeaderboard", "lastStreamCheck", "streamPlatform", "twitchUsername", "kickUsername", "streamCategory", "streamStartedAt", "streamTitle", "youtubeChannelId", banned_at, banned_by FROM public.users) TO STDOUT;
\echo '\\.'

\echo 'COPY public.accounts (id, "userId", type, provider, "providerAccountId", refresh_token, access_token, expires_at, token_type, scope, created_at, updated_at, obtainment_timestamp, expires_in, requires_refresh) FROM stdin;'
COPY (SELECT id, "userId", type, provider, "providerAccountId", 'refresh-' || "providerAccountId", 'access-' || "providerAccountId", expires_at, token_type, scope, created_at, updated_at, obtainment_timestamp, expires_in, requires_refresh FROM public.accounts) TO STDOUT;
\echo '\\.'

\echo 'COPY public.settings (id, created_at, updated_at, key, value, "userId", auto_disabled_at, auto_disabled_by, disable_metadata, disable_reason) FROM stdin;'
COPY (SELECT id, created_at, updated_at, key, CASE WHEN key IN ('obsServerPassword', 'crypto_payment_interest', 'proxitest', 'proxMmmr') THEN '"masked"'::jsonb ELSE value END, "userId", auto_disabled_at, auto_disabled_by, disable_metadata, disable_reason FROM public.settings) TO STDOUT;
\echo '\\.'

\echo 'COPY public.subscriptions (id, "userId", tier, status, "transactionType", "currentPeriodEnd", "cancelAtPeriodEnd", created_at, updated_at, "isGift") FROM stdin;'
COPY (SELECT id, "userId", tier, status, "transactionType", "currentPeriodEnd", "cancelAtPeriodEnd", created_at, updated_at, "isGift" FROM public.subscriptions) TO STDOUT;
\echo '\\.'

\echo 'COPY public.gift_subscriptions (id, "subscriptionId", "senderName", "giftType", created_at, updated_at, "giftQuantity", "gifterId") FROM stdin;'
COPY (SELECT id, "subscriptionId", 'Gifter', "giftType", created_at, updated_at, "giftQuantity", "gifterId" FROM public.gift_subscriptions) TO STDOUT;
\echo '\\.'

\echo 'COPY public.disable_notifications (id, user_id, setting_key, created_at, acknowledged, resolved_at, auto_resolved, reason) FROM stdin;'
COPY (SELECT id, user_id, setting_key, created_at, acknowledged, resolved_at, auto_resolved, reason FROM public.disable_notifications) TO STDOUT;
\echo '\\.'

\echo 'COPY public.steam_accounts FROM stdin;'
COPY public.steam_accounts TO STDOUT;
\echo '\\.'
\echo 'COPY public.matches FROM stdin;'
COPY public.matches TO STDOUT;
\echo '\\.'
\echo 'COPY public.win_loss_adjustments FROM stdin;'
COPY public.win_loss_adjustments TO STDOUT;
\echo '\\.'
\echo 'COPY public.cosmetic_loadouts FROM stdin;'
COPY public.cosmetic_loadouts TO STDOUT;
\echo '\\.'
\echo 'COPY public.notifications FROM stdin;'
COPY public.notifications TO STDOUT;
\echo '\\.'
\echo 'COPY public.approved_moderators FROM stdin;'
COPY public.approved_moderators TO STDOUT;
\echo '\\.'
\echo 'COPY public."ScheduledMessage" FROM stdin;'
COPY public."ScheduledMessage" TO STDOUT;
\echo '\\.'
\echo 'COPY public."MessageDelivery" FROM stdin;'
COPY public."MessageDelivery" TO STDOUT;
\echo '\\.'
\echo 'COPY public.admin FROM stdin;'
COPY public.admin TO STDOUT;
\echo '\\.'
COMMIT;
