var app = require('..');

app().use(function (req, res) {
  res.download('a.txt');
  res.unreached();
  Files.download('b.txt');
});
