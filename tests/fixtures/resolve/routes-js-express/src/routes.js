const { Router } = require('express');
const articles = require('./articles');
const { required } = require('./auth');

const router = Router();
router.use('/articles', required, articles);
module.exports = router;
