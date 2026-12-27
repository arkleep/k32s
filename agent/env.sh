. "$HOME/export-esp.sh"
. "$HOME/.espressif/tools/activate_idf_v6.1.1.sh" >/dev/null 2>&1
export IDF_PATH="$HOME/.espressif/v6.1.1/esp-idf"
export SSL_CERT_FILE=/etc/ssl/cert.pem
export PATH="$IDF_PATH/tools:$HOME/.espressif/tools/python/v6.1.1/venv/bin:$PATH"
