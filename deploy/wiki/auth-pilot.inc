    location /gotrue/ {
        error_log /dev/null;
        proxy_pass http://gotrue:9999/;
    }
