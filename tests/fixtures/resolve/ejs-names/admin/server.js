import express from 'express';
import layouts from 'express-ejs-layouts';
import path from 'node:path';

const app = express();
app.set('view engine', 'ejs');
app.set('views', path.join(import.meta.dirname, 'views'));
app.use(layouts);

export function dashboard(req, res) {
  res.render('index', { title: 'Admin' });
}
export function bare(req, res) {
  res.render('login', { layout: false });
}
