const express = require('express');
const routes = require('./routes');
const { errors } = require('./auth');

const app = express();
app.use(express.json());
app.use('/api', routes);
app.get('/health', (req, res) => res.send('ok'));
app.get('view engine');
app.use(errors);
app.listen(80);
