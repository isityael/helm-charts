{{/*
Override upstream traefik.image-name to support empty registry field.
Image Updater writes the full image path (registry/repo) into
image.repository, leaving image.registry empty.
*/}}
{{- define "traefik.image-name" -}}
{{- if .Values.image.registry -}}
{{- printf "%s/%s:%s" .Values.image.registry .Values.image.repository (.Values.image.tag | default .Chart.AppVersion) }}
{{- else -}}
{{- printf "%s:%s" .Values.image.repository (.Values.image.tag | default .Chart.AppVersion) }}
{{- end -}}
{{- end -}}

{{/* Internal HTTP only: TLS and certificates belong to the shared gateway. */}}
{{- define "traefik.securityTxtCaddyfile" -}}
{
    admin off
    auto_https off
    persist_config off
    storage_clean_interval off
}
:8080 {
    root * /usr/share/caddy
    header -Server
    {{- with .Values.securityTxt.webFinger }}
    {{- if or .domain .issuer }}
    {{- if not (and (has .domain $.Values.securityTxt.hostnames) (regexMatch "^[a-z0-9-]+([.][a-z0-9-]+)+$" .domain)) }}
    {{- fail "webFinger.domain must be an explicit securityTxt hostname" }}
    {{- end }}
    {{- if not (regexMatch "^https://[a-zA-Z0-9.-]+(/[a-zA-Z0-9._~/-]*)?$" .issuer) }}
    {{- fail "webFinger.issuer must be a fixed HTTPS issuer URL" }}
    {{- end }}
    @discovery {
        host {{ .domain }}
        method GET HEAD
        path /.well-known/webfinger
        expression `{query.resource}.matches('^acct:[a-zA-Z0-9._+-]+@{{ replace "." "[.]" .domain }}$')`
    }
    handle @discovery {
        header Content-Type application/jrd+json
        header Cache-Control no-store
        respond <<JRD
        {"subject":"{query.resource}","links":[{"rel":"http://openid.net/specs/connect/1.0/issuer","href":"{{ .issuer }}"}]}
        JRD
    }
    {{- end }}
    {{- end }}
    file_server
    handle_errors {
        header -Server
        respond "" {err.status_code}
    }
}
{{- end -}}
