const express = require('express');
const { API_PREFIX } = require('./paths');
const users = require('./users');
const auth = require('./auth');
const app = require('express')();
const v = '2';

app.use(API_PREFIX, users);
app.use(`/api/v${v}`, users);
app.use(['/admin', '/internal'], auth);
app.get('/public', home);
app.get('/admin/panel', home);
app.use('/files', require('./files'));
require('./late')(app);

function home(req, res) {}
