const path = require('path');
const express = require('express');
const app = express();

app.set('view engine', 'ejs');
app.set('views', [path.join(__dirname, 'views'), path.join(__dirname, 'views/shared')]);
app.locals.format = { price(value) { return value.toFixed(2); } };
app.locals.shout = function (text) { return text.toUpperCase(); };

app.get('/', function home(req, res) {
  res.render('index', { items: [], title: 'Shop' });
});
app.get('/item', (req, res) => res.render(req.query.wide ? 'item/wide' : 'item/show', { item: {} }));
app.get('/any', (req, res) => res.render(`item/${req.query.kind}`));

module.exports = app;
