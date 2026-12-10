# Rank three passages against a query. Ruby 2.7+, standard library only.
#
#   EMBEDBLAZE_TOKEN=... ruby examples/client.rb
require "json"
require "net/http"

URL = URI(ENV.fetch("EMBEDBLAZE_URL", "http://127.0.0.1:8869") + "/v1/embed")

def embed(kind, texts, timeout)
  req = Net::HTTP::Post.new(URL, "Authorization" => "Bearer #{ENV.fetch('EMBEDBLAZE_TOKEN')}",
                                 "Content-Type" => "application/json")
  req.body = JSON.generate(kind: kind, texts: texts)
  res = Net::HTTP.start(URL.host, URL.port, open_timeout: 2, read_timeout: timeout) { |http| http.request(req) }
  raise "embedblaze: #{res.code} #{res.body}" unless res.is_a?(Net::HTTPSuccess)

  JSON.parse(res.body).fetch("vectors")
end

passages = [
  "To reset your password, click 'Forgot password' on the sign-in screen.",
  "Export your contacts to a CSV file from the Contacts list.",
  "Para cambiar la contraseña, abre Ajustes y elige Seguridad."
]
p = embed("passage", passages, 60)
q = embed("query", ["I forgot my password"], 2).first
passages.zip(p).map { |text, v| [q.zip(v).sum { |a, b| a * b }, text] }.sort.reverse.each do |score, text|
  puts format("%.3f  %s", score, text)
end
