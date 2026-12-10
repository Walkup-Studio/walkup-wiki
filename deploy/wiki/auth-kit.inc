# Google OAuth uses an implicit callback. The Web client subsequently refreshes its token.
location = /gotrue/authorize {
    if ($request_method != GET) { return 405; }
    if ($arg_provider != google) { return 403; }
    error_log /dev/null;
    proxy_pass http://gotrue:9999/authorize;
}
location = /gotrue/callback {
    if ($request_method != GET) { return 405; }
    error_log /dev/null;
    proxy_pass http://gotrue:9999/callback;
}
location = /gotrue/token {
    if ($request_method != POST) { return 405; }
    if ($args != "grant_type=refresh_token") { return 403; }
    error_log /dev/null;
    proxy_pass http://gotrue:9999/token;
}
location = /gotrue/user {
    if ($request_method != GET) { return 405; }
    proxy_pass http://gotrue:9999/user;
}
location = /gotrue/settings {
    if ($request_method != GET) { return 405; }
    proxy_pass http://gotrue:9999/settings;
}
location = /gotrue/logout {
    if ($request_method != POST) { return 405; }
    if ($args != "scope=local") { return 403; }
    proxy_pass http://gotrue:9999/logout;
}
location /gotrue/ { return 404; }
