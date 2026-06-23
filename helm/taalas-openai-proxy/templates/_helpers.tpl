{{/*
Expand the name of the chart.
*/}}
{{- define "taalas-openai-proxy.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{/*
Create a default fully qualified app name.
*/}}
{{- define "taalas-openai-proxy.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- $name := default .Chart.Name .Values.nameOverride -}}
{{- if contains $name .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/*
Create chart name and version as used by the chart label.
*/}}
{{- define "taalas-openai-proxy.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{/*
Common labels.
*/}}
{{- define "taalas-openai-proxy.labels" -}}
helm.sh/chart: {{ include "taalas-openai-proxy.chart" . }}
app.kubernetes.io/name: {{ include "taalas-openai-proxy.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{/*
Selector labels.
*/}}
{{- define "taalas-openai-proxy.selectorLabels" -}}
app.kubernetes.io/name: {{ include "taalas-openai-proxy.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{/*
Create the name of the service account to use.
*/}}
{{- define "taalas-openai-proxy.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "taalas-openai-proxy.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- default "default" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{/*
Resolve secret name used for PROXY_API_KEY.
*/}}
{{- define "taalas-openai-proxy.proxyApiKeySecretName" -}}
{{- if .Values.proxyApiKey.existingSecret -}}
{{- .Values.proxyApiKey.existingSecret -}}
{{- else -}}
{{- printf "%s-auth" (include "taalas-openai-proxy.fullname" .) -}}
{{- end -}}
{{- end -}}
